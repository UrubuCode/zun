use crate::check::*;

impl Checker<'_> {
    pub(in crate::check) fn check_assign(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::Assign { target, value, .. } = expr else {
            unreachable!()
        };
        let mut value = self.check_expr(cx, value);
        let text = self.text(target).to_string();
        match cx.lookup(&text) {
            Some(slot) => {
                cx.mutated.insert(slot);
                let slot_ty = cx.locals[slot as usize];
                // `let last = 0; last = null`: a literal `null` / `undefined`
                // would be converted to the inferred number.
                let nullish = Self::is_nullish_value(&value);
                if nullish && matches!(slot_ty, Ty::F64 | Ty::Boolean | Ty::String | Ty::Int(_)) {
                    if let Some(&declared_at) = cx.inferred_lets.get(&slot) {
                        self.retyped_lets.insert(declared_at);
                    }
                }
                coerce_numeric_literal(&mut value, slot_ty);
                if !slot_ty.is_error()
                    && !value.ty.is_error()
                    && !self.is_assignable(value.ty, slot_ty)
                {
                    if let Some(&declared_at) = cx.inferred_lets.get(&slot) {
                        self.retyped_lets.insert(declared_at);
                    }
                    self.error(
                        value.span,
                        format!("cannot assign {:?} to {slot_ty:?}", value.ty),
                    );
                }
                // A dynamic value stored into a typed primitive slot is
                // unboxed so the slot holds the primitive itself.
                value = Self::unbox_to(value, slot_ty);
                let mirror_global = cx.is_module_scope
                    && self.module_globals.contains(&text)
                    && self.globals_read_in_functions.contains(&text)
                    && cx.scopes.iter().find_map(|s| s.get(&text).copied()) == Some(slot)
                    && (slot_ty == Ty::Function(hir::DYNAMIC_FUNCTION)
                        || (!matches!(slot_ty, Ty::Function(_))
                            && !matches!(value.ty, Ty::Function(_))));
                let store = hir::Expr {
                    ty: slot_ty,
                    kind: if cx.boxed.contains(&slot) {
                        hir::ExprKind::CellStore {
                            slot,
                            value: Box::new(value),
                        }
                    } else {
                        hir::ExprKind::Assign {
                            slot,
                            value: Box::new(value),
                        }
                    },
                    span,
                };
                if mirror_global {
                    // Mirror the new value to the realm global store so
                    // function bodies (which read it via `globalGet`)
                    // observe it.
                    //
                    // `ZUN_MIRROR_TRACE=1` reports every site that gets a
                    // mirror, and which of the two forms it takes. A binding
                    // that lives in a `<Module>` static mirrors with one
                    // `stsfld`; every other one pays a `box.any` plus a
                    // `globalSet` builtin call emitted *beside* the plain
                    // store, on every iteration of a module-scope loop that
                    // assigns it.
                    // The expensive form was only findable by disassembling,
                    // and it was worth 680x on a 2M-iteration top-level loop:
                    // whether a name is mirrored depends on
                    // `globals_read_in_functions`, which is a word scan
                    // (`collect_identifier_words`) over the source text of
                    // every function span, the prelude's included, so a
                    // top-level name that merely *appears* as an identifier
                    // word anywhere gets a mirror. Renaming `sum` to `zzq7`
                    // removed it; `sum` now reaches the static instead, which
                    // is why the trace has to say which form was emitted.
                    trace_mirror(&text, self.module_global_fields.contains_key(&text));
                    let boxed_slot = cx.boxed.contains(&slot);
                    let make_read = || hir::Expr {
                        kind: if boxed_slot {
                            hir::ExprKind::CellLoad { slot }
                        } else {
                            hir::ExprKind::Local(slot)
                        },
                        ty: slot_ty,
                        span,
                    };
                    let read = make_read();
                    let mirror = self.global_set_expr(&text, make_read(), span);
                    return hir::Expr {
                        ty: slot_ty,
                        kind: hir::ExprKind::Sequence {
                            effect: Box::new(hir::Expr {
                                ty: slot_ty,
                                kind: hir::ExprKind::Sequence {
                                    effect: Box::new(store),
                                    value: Box::new(mirror),
                                },
                                span,
                            }),
                            value: Box::new(read),
                        },
                        span,
                    };
                }
                store
            }
            None => {
                if let Some(capture) = cx.captures.get(&text).cloned() {
                    cx.mutated.insert(capture.outer_slot);
                    if capture.mode == hir::CaptureMode::ByValue {
                        self.error(target.span, "cannot assign to a read-only closure capture");
                        return self.poison(span);
                    }
                    let cell = hir::Expr {
                        kind: hir::ExprKind::CaptureLoad {
                            environment_slot: capture.environment_slot,
                            ty: capture.ty,
                            mode: capture.mode,
                        },
                        ty: capture.ty,
                        span,
                    };
                    let value = self.forward_capture_write(cx, &text, cell, value);
                    let store = hir::Expr {
                        kind: hir::ExprKind::CaptureStore {
                            environment_slot: capture.environment_slot,
                            ty: capture.ty,
                            mode: capture.mode,
                            value: Box::new(value),
                        },
                        ty: capture.ty,
                        span,
                    };
                    // A closure writing a captured module global also updates the
                    // realm store, which module-scope reads consult once any
                    // function body assigns the name.
                    if self.module_globals.contains(&text)
                        && cx.module_captures.contains(&text)
                        && !matches!(capture.ty, Ty::Function(_))
                    {
                        let load = || hir::Expr {
                            kind: hir::ExprKind::CaptureLoad {
                                environment_slot: capture.environment_slot,
                                ty: capture.ty,
                                mode: capture.mode,
                            },
                            ty: capture.ty,
                            span,
                        };
                        let set = self.global_set_expr(&text, load(), span);
                        return hir::Expr {
                            kind: hir::ExprKind::Sequence {
                                effect: Box::new(hir::Expr {
                                    kind: hir::ExprKind::Sequence {
                                        effect: Box::new(store),
                                        value: Box::new(set),
                                    },
                                    ty: capture.ty,
                                    span,
                                }),
                                value: Box::new(load()),
                            },
                            ty: capture.ty,
                            span,
                        };
                    }
                    return store;
                }
                // Assignment to a module global (top-level `let`/`const`)
                // stores through `globalSet`.
                if self.module_globals.contains(&text) {
                    if !value.ty.is_error() {
                        self.global_stores.entry(text.clone()).or_default().push(value.ty);
                        if let Some(&(declared_at, ty)) = self.inferred_globals.get(&text) {
                            if !self.store_keeps_type(value.ty, ty) {
                                self.retyped_lets.insert(declared_at);
                            }
                        }
                    }
                    return self.global_set_expr(&text, value, span);
                }
                // Assignment to an undeclared / not-yet-declared (TDZ) name:
                // evaluate the value, then raise a run-time ReferenceError.
                let known_declaration = self.by_name.contains_key(&text)
                    || self.classes_by_name.contains_key(&text)
                    || self.realm_globals.contains_key(&text);
                let known_declaration = known_declaration && !self.is_replaced_global(&text);
                if known_declaration {
                    // Assigning to a class or function declaration's own name
                    // is a run-time TypeError in JS, not a compile error: the
                    // binding is immutable and a class body is strict code, so
                    // `class D { static f() { D = 1 } }` must throw when `f`
                    // runs. Reporting "unknown variable" here was both the
                    // wrong moment and the wrong message -- reading the same
                    // name in the same place already worked.
                    if let Some(&helper) = self.by_name.get("__zunAssignToConstant") {
                        let throw = hir::Expr {
                            kind: hir::ExprKind::Call {
                                func: helper,
                                args: Vec::new(),
                            },
                            ty: Ty::Any,
                            span,
                        };
                        return hir::Expr {
                            kind: hir::ExprKind::Sequence {
                                effect: Box::new(value),
                                value: Box::new(throw),
                            },
                            ty: Ty::Any,
                            span,
                        };
                    }
                    self.error(target.span, format!("unknown variable `{text}`"));
                    return self.poison(span);
                }
                // A module is strict code; a body compiled from a string is
                // not, unless it says so.
                let strict = !self.sloppy_source;
                if let Some((id, _)) = zun_natives::resolve("realm", "globalAssign") {
                    return hir::Expr {
                        kind: hir::ExprKind::CallBuiltin {
                            id,
                            args: vec![
                                Self::string_literal(text.clone(), span),
                                Self::box_to_any(value),
                                hir::Expr {
                                    kind: hir::ExprKind::Boolean(strict),
                                    ty: Ty::Boolean,
                                    span,
                                },
                            ],
                        },
                        ty: Ty::Any,
                        span,
                    };
                }
                self.error(target.span, format!("unknown variable `{text}`"));
                self.poison(span)
            }
        }
    }

    pub(in crate::check) fn check_index_assign(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::IndexAssign {
            object,
            index,
            value,
            ..
        } = expr
        else {
            unreachable!()
        };
        let object = self.check_expr(cx, object);
        // Computed property store on a dynamic receiver: a Symbol key
        // routes to the symbol-keyed slot, a string/number key to the
        // ordinary dynamic property. The key and value are boxed to `Any`.
        if matches!(object.ty, Ty::Any | Ty::DynamicObject | Ty::Instance(_)) {
            let key = self.check_expr(cx, index);
            self.mark_this_closure(value);
            let value = self.check_expr(cx, value);
            self.closure_takes_this = false;
            // The computed form of the by-name refusal above. A key sema can
            // read names one field; any other key could reach any of them, and
            // there is no receiver to narrow by, so every inferred field is
            // refused. Over-refusing costs the optimisation; under-refusing
            // would answer `NaN` for a string the program really stored.
            if !Self::value_is_provably_number(value.ty) && self.span_is_user_code(span) {
                match &key.kind {
                    hir::ExprKind::String(name) => {
                        let name = name.clone();
                        self.widen_inferred_fields_named(&name);
                    }
                    _ => self.widen_every_inferred_field(),
                }
            }
            let boxed = if value.ty == Ty::Any {
                value
            } else {
                hir::Expr {
                    span: value.span,
                    kind: hir::ExprKind::BoxAny {
                        value: Box::new(value),
                    },
                    ty: Ty::Any,
                }
            };
            return hir::Expr {
                kind: hir::ExprKind::DynamicSetValue {
                    object: Box::new(object),
                    key: Box::new(key),
                    value: Box::new(boxed),
                },
                ty: Ty::Any,
                span,
            };
        }
        // `fn[key] = v`: a function is an object, so a computed key store is an
        // ordinary dynamic property store.
        if matches!(object.ty, Ty::Function(_)) {
            let key = self.check_expr(cx, index);
            let value = self.check_expr(cx, value);
            return hir::Expr {
                kind: hir::ExprKind::DynamicSetValue {
                    object: Box::new(object),
                    key: Box::new(Self::box_to_any(key)),
                    value: Box::new(Self::box_to_any(value)),
                },
                ty: Ty::Any,
                span,
            };
        }
        if object.ty == Ty::Proxy {
            let key = self.check_expr(cx, index);
            let value = self.check_expr(cx, value);
            return self.proxy_set(object, key, value, span);
        }
        // `view[i] = v` on a byte-buffer view (Buffer / typed array)
        // stores one element via the kind's `set` intrinsic.
        if let Ty::BufferView(kind) = object.ty {
            let mut index = self.check_expr(cx, index);
            Self::coerce_index_literal(cx, &mut index, Ty::Int(IntKind::U64));
            if index.ty == Ty::F64 {
                index = self.coerce_array_index(index);
            }
            if !index.ty.is_int() && !index.ty.is_error() {
                let value = self.check_expr(cx, value);
                return hir::Expr {
                    kind: hir::ExprKind::DynamicSetValue {
                        object: Box::new(Self::box_to_any(object)),
                        key: Box::new(Self::box_to_any(index)),
                        value: Box::new(Self::box_to_any(value)),
                    },
                    ty: Ty::Any,
                    span,
                };
            }
            if let Some((native, _ret, params)) = crate::typed_arrays::method(kind, "set") {
                // params = [index, element]; the element type is the kind's.
                let elem_ty = params.get(1).copied().unwrap_or(Ty::Int(IntKind::U8));
                let mut value = self.check_expr(cx, value);
                // An element read stored into an element is ToNumber of the read:
                // `undefined` is `NaN`, and the integer conversion below makes that
                // 0. It therefore stays a widened `number` (never collapsed to the
                // raw typed read, whose out-of-range placeholder the store rejects).
                let from_element_read = Self::is_typed_element_read(cx, &value);
                value = Self::narrow_typed_element(cx, value);
                // A `Float64Array` read is already an `f64`; the explicit conversion is
                // what turns its out-of-range placeholder into `NaN` before the store.
                if from_element_read && value.ty == Ty::F64 && !matches!(value.kind, hir::ExprKind::Convert { .. }) {
                    let span = value.span;
                    value = hir::Expr {
                        kind: hir::ExprKind::Convert { value: Box::new(value) },
                        ty: Ty::F64,
                        span,
                    };
                }
                let value_ty = value.ty;
                // A value the element type cannot take (a BigInt into a
                // `BigInt64Array`, a string, ...) is converted at run time.
                if !value.ty.is_error()
                    && (!self.is_assignable(value.ty, elem_ty) || value.ty == Ty::Any)
                    && !(elem_ty.is_int() && value.ty == Ty::F64)
                    && !matches!(value.ty, Ty::Int(_) | Ty::Float(_))
                {
                    return hir::Expr {
                        kind: hir::ExprKind::DynamicSetValue {
                            object: Box::new(Self::box_to_any(object)),
                            key: Box::new(Self::box_to_any(index)),
                            value: Box::new(Self::box_to_any(value)),
                        },
                        ty: Ty::Any,
                        span,
                    };
                }
                // A widened integer element read stored into an integer element
                // narrows directly (flat: never through arithmetic).
                if !from_element_read {
                    narrow_js_number(&mut value, elem_ty);
                    coerce_numeric_literal(&mut value, elem_ty);
                }
                // A JS `number` stored into an integer element is
                // converted (NaN -> 0, truncation) like a typed-array set.
                if elem_ty.is_int() && value.ty == Ty::F64 {
                    let value_span = value.span;
                    value = hir::Expr {
                        kind: hir::ExprKind::Convert {
                            value: Box::new(value),
                        },
                        ty: elem_ty,
                        span: value_span,
                    };
                }
                // A JS `number` stored into a `Float32Array` element rounds
                // to the nearest f32 (overflow -> Infinity, NaN stays NaN).
                if elem_ty == Ty::F32 && (value.ty == Ty::F64 || value.ty.is_int()) {
                    let value_span = value.span;
                    value = hir::Expr {
                        kind: hir::ExprKind::Convert {
                            value: Box::new(value),
                        },
                        ty: elem_ty,
                        span: value_span,
                    };
                }
                if !value.ty.is_error() && !self.is_assignable(value.ty, elem_ty) {
                    self.error(value.span, format!("buffer element must be {elem_ty:?}"));
                }
                if let Some((id, _)) = zun_natives::resolve("buffer", native) {
                    // The store intrinsic yields a bool; the expression's
                    // value is the assigned element (JS assignment result).
                    return hir::Expr {
                        kind: hir::ExprKind::CallBuiltin {
                            id,
                            args: vec![object, index, value],
                        },
                        ty: if value_ty.is_error() {
                            elem_ty
                        } else {
                            value_ty
                        },
                        span,
                    };
                }
            }
            self.error(span, "missing buffer index intrinsic");
            return self.poison(span);
        }
        let mut index = self.check_expr(cx, index);
        let value = self.check_expr(cx, value);
        let value_ty = value.ty;
        if object.ty == Ty::Array && Self::names_no_element(&index) {
            index = Self::box_to_any(index);
        }
        if object.ty == Ty::Array && matches!(index.ty, Ty::Any | Ty::DynamicObject) {
            // A dynamic key follows ToPropertyKey at run time (objects run
            // toString, canonical index strings address elements).
            return hir::Expr {
                kind: hir::ExprKind::DynamicSetValue {
                    object: Box::new(object),
                    key: Box::new(index),
                    value: Box::new(Self::box_to_any(value)),
                },
                ty: Ty::Any,
                span,
            };
        }
        Self::coerce_index_literal(cx, &mut index, Ty::INT);
        if object.ty != Ty::Array && !object.ty.is_error() {
            self.error(object.span, "indexing requires an Array");
        }
        let index = self.coerce_array_index(index);
        hir::Expr {
            kind: hir::ExprKind::ArraySet {
                object: Box::new(object),
                index: Box::new(index),
                value: Box::new(value),
            },
            ty: value_ty,
            span,
        }
    }

    pub(in crate::check) fn check_field_assign(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::FieldAssign {
            object,
            field,
            value,
            ..
        } = expr
        else {
            unreachable!()
        };
        if let ast::Expr::PrivateField {
            object: private_object,
            field,
            ..
        } = object.as_ref()
        {
            if let ast::Expr::Ident(class_name) = private_object.as_ref() {
                if cx.lookup(self.text(class_name)).is_none() {
                    if let Some(&class_index) = self.classes_by_name.get(self.text(class_name)) {
                        let internal = format!("#{}#{}", self.text(class_name), self.text(field));
                        if let Some((field_slot, ty)) = self.static_field_of(class_index, &internal)
                        {
                            let mut value = self.check_expr(cx, value);
                            coerce_numeric_literal(&mut value, ty);
                            if !ty.is_error()
                                && !value.ty.is_error()
                                && !self.is_assignable(value.ty, ty)
                            {
                                self.error(
                                    value.span,
                                    format!(
                                        "cannot assign {:?} to private static field of type {ty:?}",
                                        value.ty
                                    ),
                                );
                            }
                            return hir::Expr {
                                kind: hir::ExprKind::StaticFieldSet {
                                    class: class_index,
                                    field_slot,
                                    value: Box::new(value),
                                },
                                ty,
                                span,
                            };
                        }
                    }
                }
            }
            // `receiver.#static = v` through anything but the class's own
            // name: the same run-time brand check as the read.
            if let Some((owner, true)) =
                self.private_owner_at(cx.this_class, span.start, self.text(field))
            {
                if let Some(expr) = self.branded_static_private(
                    cx,
                    owner,
                    private_object,
                    field,
                    PrivateUse::Write(value),
                    span,
                ) {
                    return expr;
                }
            }
            let peeled_object = Box::new(self.peel_this_cast(cx, private_object));
            let private_object = &peeled_object;
            let checked_object = self.check_expr(cx, private_object);
            let private_name = self.text(field).to_string();
            let checked_object = self.assume_private_receiver(cx, checked_object, &private_name);
            let name = self.text(field).to_string();
            let Some(class) = (match checked_object.ty {
                Ty::Instance(class) => Some(class),
                _ => None,
            }) else {
                self.error(span, "private fields require an instance receiver");
                return self.poison(span);
            };
            if cx.this_class != Some(class)
                && self
                    .private_owner_at(cx.this_class, span.start, &name)
                    .map(|(owner, _)| owner)
                    != Some(class)
            {
                self.error(
                    field.span,
                    "private field is only accessible inside its declaring class",
                );
                return self.poison(span);
            }
            let Some((field_slot, ty)) = self.private_field_of(class, &name) else {
                if !self.has_private_member(class, &name) {
                    self.error(field.span, format!("unknown private field `#{name}`"));
                    return self.poison(span);
                }
                // A private method or getter-only accessor is not
                // writable: the assignment throws a TypeError.
                if self.method_of(class, &format!("set_{name}")).is_none() {
                    return self.runtime_type_error(cx, span);
                }
                // Private setter (`set #x(v)`): store through the
                // ordinary member path under the `#`-prefixed name.
                let fallback = ast::Expr::FieldAssign {
                    object: private_object.clone(),
                    field: *field,
                    value: value.clone(),
                    span,
                };
                return self.check_expr(cx, &fallback);
            };
            let mut value = self.check_expr(cx, value);
            coerce_numeric_literal(&mut value, ty);
            // The same rule as the public site below. A private field is never
            // inferred today (`literal_field_ty` refuses them outright), so
            // this records nothing; it is here because the proof belongs at
            // every write site rather than at one of them.
            if self.write_contradicts_slot(&value, ty) {
                if let Some(layout_name) = self.private_layout_name(class, &name) {
                    self.widen_inferred_field(class, &layout_name);
                }
            }
            if !ty.is_error() && !value.ty.is_error() && !self.is_assignable(value.ty, ty) {
                self.error(
                    value.span,
                    format!(
                        "cannot assign {:?} to private field of type {ty:?}",
                        value.ty
                    ),
                );
            }
            return hir::Expr {
                kind: hir::ExprKind::FieldSet {
                    object: Box::new(checked_object),
                    class,
                    field_slot,
                    value: Box::new(value),
                },
                ty,
                span,
            };
        }
        let fname = self.text(field).to_string();
        if let ast::Expr::Ident(class_name) = object.as_ref() {
            if let Some(&class_index) = self.classes_by_name.get(self.text(class_name)) {
                if let Some((field_slot, ty)) = self.static_field_of(class_index, &fname) {
                    let mut value = self.check_expr(cx, value);
                    coerce_numeric_literal(&mut value, ty);
                    if !ty.is_error() && !value.ty.is_error() && !self.is_assignable(value.ty, ty) {
                        self.error(
                            value.span,
                            format!(
                                "cannot assign {:?} to static field of type {ty:?}",
                                value.ty
                            ),
                        );
                    }
                    return hir::Expr {
                        kind: hir::ExprKind::StaticFieldSet {
                            class: self.static_field_owner(class_index, &fname),
                            field_slot,
                            value: Box::new(value),
                        },
                        ty,
                        span,
                    };
                }
            }
        }
        let object = self.check_expr(cx, object);
        self.mark_this_closure(value);
        let mut value = self.check_expr(cx, value);
        self.closure_takes_this = false;
        match object.ty {
            Ty::Instance(class) => match self.field_of(class, &fname) {
                Some((slot, ty)) => {
                    coerce_numeric_literal(&mut value, ty);
                    if ty == Ty::Any && matches!(value.ty, Ty::Function(_)) {
                        value = Self::box_to_any(value);
                    }
                    // A write the slot's type cannot hold refuses an inferred
                    // field: `check_impl` runs the whole check again with the
                    // declaration back at `any`, which is what it was before
                    // `literal_field_ty`.
                    if self.write_contradicts_slot(&value, ty) {
                        self.widen_inferred_field(class, &fname);
                    }
                    if !ty.is_error() && !value.ty.is_error() && !self.is_assignable(value.ty, ty) {
                        self.error(
                            value.span,
                            format!("cannot assign {:?} to field of type {ty:?}", value.ty),
                        );
                    }
                    hir::Expr {
                        kind: hir::ExprKind::FieldSet {
                            object: Box::new(object),
                            class,
                            field_slot: slot,
                            value: Box::new(value),
                        },
                        ty,
                        span,
                    }
                }
                None => {
                    let setter = format!("set_{fname}");
                    // `this['k'] = v` on a key the class does not declare is an
                    // ordinary dynamic property store, like a computed key.
                    // So is a name that one of the built-in classes lacks.
                    if self.method_of(class, &setter).is_none()
                        && (self.name_is_bracket_literal(field) || self.is_foreign_prelude_class(class, span))
                    {
                        let key = hir::Expr {
                            kind: hir::ExprKind::String(fname.clone()),
                            ty: Ty::String,
                            span: field.span,
                        };
                        let boxed = Self::box_to_any(value);
                        return hir::Expr {
                            kind: hir::ExprKind::DynamicSetValue {
                                object: Box::new(object),
                                key: Box::new(key),
                                value: Box::new(boxed),
                            },
                            ty: Ty::Any,
                            span,
                        };
                    }
                    let Some(func) = self.method_of(class, &setter) else {
                        self.error(
                            field.span,
                            format!("no field or setter `{fname}` on this type"),
                        );
                        return self.poison(span);
                    };
                    let (param_count, expected, return_ty) = {
                        let sig = &self.signatures[func as usize];
                        (
                            sig.params.len(),
                            sig.params.get(1).copied().unwrap_or(Ty::Error),
                            sig.return_ty,
                        )
                    };
                    if param_count != 2 {
                        self.error(
                            field.span,
                            format!("setter `{setter}` must take one argument"),
                        );
                        return self.poison(span);
                    }
                    coerce_numeric_literal(&mut value, expected);
                    if !expected.is_error()
                        && !value.ty.is_error()
                        && !self.is_assignable(value.ty, expected)
                    {
                        self.error(
                            value.span,
                            format!(
                                "cannot assign {:?} to setter argument of type {expected:?}",
                                value.ty
                            ),
                        );
                    }
                    if return_ty == Ty::Void && !value.ty.is_error() && value.ty != Ty::Void {
                        // An assignment expression evaluates to the
                        // assigned value, not the setter's result.
                        let value_ty = value.ty;
                        let temp = cx.declare(&self.fresh_temp_name(cx), value_ty);
                        let store = hir::Expr {
                            kind: hir::ExprKind::Assign {
                                slot: temp,
                                value: Box::new(value),
                            },
                            ty: value_ty,
                            span,
                        };
                        let call = hir::Expr {
                            kind: hir::ExprKind::MethodCall {
                                func,
                                args: vec![object, store],
                            },
                            ty: Ty::Void,
                            span,
                        };
                        return hir::Expr {
                            kind: hir::ExprKind::Sequence {
                                effect: Box::new(call),
                                value: Box::new(hir::Expr {
                                    kind: hir::ExprKind::Local(temp),
                                    ty: value_ty,
                                    span,
                                }),
                            },
                            ty: value_ty,
                            span,
                        };
                    }
                    hir::Expr {
                        kind: hir::ExprKind::MethodCall {
                            func,
                            args: vec![object, value],
                        },
                        ty: return_ty,
                        span,
                    }
                }
            },
            Ty::DynamicObject | Ty::Any => {
                // `alias.x = v` on a receiver whose class sema lost: the name
                // may be an inferred field of any class, and the value is the
                // only evidence. A number lands in the slot as itself; anything
                // else -- a string, `null`, another `any` -- refuses the
                // inference for every field of the name, which is what makes
                // `(o as any).x = "text"` answer `text` rather than `NaN`.
                if !Self::value_is_provably_number(value.ty) && self.span_is_user_code(span) {
                    self.widen_inferred_fields_named(&fname);
                }
                let boxed = if value.ty == Ty::Any {
                    value
                } else {
                    hir::Expr {
                        span: value.span,
                        kind: hir::ExprKind::BoxAny {
                            value: Box::new(value),
                        },
                        ty: Ty::Any,
                    }
                };
                hir::Expr {
                    kind: hir::ExprKind::DynamicSet {
                        object: Box::new(object),
                        name: fname,
                        value: Box::new(boxed),
                    },
                    ty: Ty::Any,
                    span,
                }
            }
            // `arr.length = n` (truncation; growth is not supported):
            // lowered to a clamped splice removing the tail.
            Ty::Array if fname == "length" => {
                // Shrinks or grows (holes) through the dynamic length setter.
                let boxed = if value.ty == Ty::Any {
                    value
                } else {
                    hir::Expr {
                        span: value.span,
                        kind: hir::ExprKind::BoxAny {
                            value: Box::new(value),
                        },
                        ty: Ty::Any,
                    }
                };
                hir::Expr {
                    kind: hir::ExprKind::DynamicSet {
                        object: Box::new(object),
                        name: fname,
                        value: Box::new(boxed),
                    },
                    ty: Ty::Any,
                    span,
                }
            }
            // `re.lastIndex = v`: the regex's own writable data slot.
            Ty::RegExp if fname == "lastIndex" => {
                let Some((id, _)) = zun_natives::resolve("collections", "regexpSetLastIndex")
                else {
                    self.error(span, "missing RegExp intrinsic");
                    return self.poison(span);
                };
                let held = Self::box_to_any(value);
                hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id,
                        args: vec![object, held],
                    },
                    ty: Ty::Any,
                    span,
                }
            }
            // `proxy.key = v` routes through the handler's `set` trap.
            Ty::Proxy => {
                let key = hir::Expr {
                    kind: hir::ExprKind::String(fname),
                    ty: Ty::String,
                    span,
                };
                self.proxy_set(object, key, value, span)
            }
            Ty::Error => self.poison(span),
            // A byte view (a Node `Buffer`) carries expando properties.
            Ty::Function(_) | Ty::BufferView(_) | Ty::Buffer => {
                let boxed = if value.ty == Ty::Any || matches!(value.ty, Ty::Function(_)) {
                    value
                } else {
                    hir::Expr {
                        span: value.span,
                        kind: hir::ExprKind::BoxAny {
                            value: Box::new(value),
                        },
                        ty: Ty::Any,
                    }
                };
                hir::Expr {
                    kind: hir::ExprKind::DynamicSet {
                        object: Box::new(object),
                        name: fname,
                        value: Box::new(boxed),
                    },
                    ty: Ty::Any,
                    span,
                }
            }
            Ty::WeakMap | Ty::WeakSet | Ty::WeakRef | Ty::FinalizationRegistry => hir::Expr {
                kind: hir::ExprKind::DynamicSet {
                    object: Box::new(Self::box_to_any(object)),
                    name: fname,
                    value: Box::new(Self::box_to_any(value)),
                },
                ty: Ty::Any,
                span,
            },
            other => {
                self.error(object.span, format!("type {other:?} has no fields"));
                self.poison(span)
            }
        }
    }
}

/// `ZUN_MIRROR_TRACE=1`: report each module-scope binding whose writes also
/// write shared storage, once per name, and which storage it is.
///
/// The mirror is invisible in the source and in any diagnostic; before this it
/// could only be found by disassembling `<main>` and recognising the
/// `const.str` / `box.any` / `call.builtin` triple inside the loop body. See
/// the comment at the call site for why a name gets a mirror at all.
///
/// `in_module_static` distinguishes the cheap form (one `stsfld` into the
/// synthetic `<Module>` type) from the expensive one (`box.any` plus a
/// `globalSet` host call). Reporting both as the latter is what a reader would
/// take as the cost, so the line says which it is.
fn trace_mirror(name: &str, in_module_static: bool) {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static REPORTED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    if std::env::var_os("ZUN_MIRROR_TRACE").is_none_or(|v| v.is_empty() || v == "0") {
        return;
    }
    let reported = REPORTED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut reported = match reported.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if !reported.insert(name.to_string()) {
        return;
    }
    if in_module_static {
        eprintln!(
            "[sema] <Module> static mirror on `{name}`: every module-scope write to \
             it also emits one stsfld, because the name appears as an identifier \
             word inside some function body (globals_read_in_functions). The slot \
             is typed, so this is the cheap form."
        );
    } else {
        eprintln!(
            "[sema] realm-store mirror on `{name}`: every module-scope write to it \
             also emits box.any + a globalSet builtin, because the name appears as \
             an identifier word inside some function body (globals_read_in_functions)"
        );
    }
}
