use crate::check::*;

impl Checker<'_> {
    pub(in crate::check) fn check_static_field(
        &mut self,
        _cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::StaticField { class, field, .. } = expr else {
            unreachable!()
        };
        let class_name = self.text(class).to_string();
        let Some(&class_index) = self.classes_by_name.get(&class_name) else {
            self.error(class.span, format!("unknown class `{class_name}`"));
            return self.poison(span);
        };
        let Some((field_slot, ty)) = self.static_field_of(class_index, self.text(field)) else {
            self.error(
                field.span,
                format!("unknown static field `{}`", self.text(field)),
            );
            return self.poison(span);
        };
        hir::Expr {
            kind: hir::ExprKind::StaticFieldGet {
                class: self.static_field_owner(class_index, self.text(field)),
                field_slot,
            },
            ty,
            span,
        }
    }

    pub(in crate::check) fn check_private_field(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::PrivateField { object, field, .. } = expr else {
            unreachable!()
        };
        let object = &Box::new(self.peel_this_cast(cx, object));
        let ast_object = object.clone();
        // `Class.#static`: a private static field is an ordinary static slot
        // under its `#`-prefixed name.
        if let ast::Expr::Ident(class_name) = object.as_ref() {
            if cx.lookup(self.text(class_name)).is_none() {
                if let Some(&class_index) = self.classes_by_name.get(self.text(class_name)) {
                    let internal = format!("#{}#{}", self.text(class_name), self.text(field));
                    if let Some((field_slot, ty)) = self.static_field_of(class_index, &internal) {
                        return hir::Expr {
                            kind: hir::ExprKind::StaticFieldGet {
                                class: class_index,
                                field_slot,
                            },
                            ty,
                            span,
                        };
                    }
                    // A static private accessor or method read by the class's
                    // own name: an ordinary static member under its `#` name.
                    if self.declares_private(class_index, self.text(field)) == Some(true) {
                        let fallback = ast::Expr::Field {
                            object: ast_object,
                            field: *field,
                            span,
                        };
                        return self.check_expr(cx, &fallback);
                    }
                }
            }
        }
        // `receiver.#static` through anything but the class's own name: the
        // receiver must be the declaring class itself, checked at run time.
        if let Some((owner, true)) =
            self.private_owner_at(cx.this_class, span.start, self.text(field))
        {
            if let Some(expr) = self.branded_static_private(cx, owner, object, field, PrivateUse::Read, span)
            {
                return expr;
            }
        }
        let object = self.check_expr(cx, object);
        let private_name = self.text(field).to_string();
        let object = self.assume_private_receiver(cx, object, &private_name);
        let name = self.text(field).to_string();
        // Private accessor (`get #x()`): not a slot, so read it through
        // the ordinary member path under its `#`-prefixed name.
        if let Ty::Instance(class) = object.ty {
            if self.private_field_of(class, &name).is_none()
                && self.has_private_member(class, &name)
            {
                let fallback = ast::Expr::Field {
                    object: ast_object,
                    field: *field,
                    span,
                };
                return self.check_expr(cx, &fallback);
            }
        }
        let Some(class) = (match object.ty {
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
            self.error(field.span, format!("unknown private field `#{name}`"));
            return self.poison(span);
        };
        hir::Expr {
            kind: hir::ExprKind::FieldGet {
                object: Box::new(object),
                class,
                field_slot,
            },
            ty,
            span,
        }
    }

    pub(in crate::check) fn check_field(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::Field { object, field, .. } = expr else {
            unreachable!()
        };
        let fname = self.text(field).to_string();
        // Built-in metadata reads folded before the receiver is checked
        // (`Function.prototype.<m>`, `<Builtin>.<fn>.length`/`.name`, ...).
        if let Some(expr) = self.field_builtin_meta(cx, object.as_ref(), &fname, span) {
            return expr;
        }
        // Reads whose receiver is a bare identifier naming a built-in or a
        // user class/enum (`Enum.Member`, `Class.staticField`, `Math.PI`, ...).
        if let ast::Expr::Ident(class_name) = object.as_ref() {
            if let Some(expr) = self.field_static_ident(cx, class_name, &fname, field, span) {
                return expr;
            }
        }
        let object = self.check_expr(cx, object);
        // Special property reads keyed on the checked receiver's type
        // (`.constructor`, `symbol.description`, `.length`/`.size`).
        let object = match self.field_special_props(object, &fname, span) {
            Ok(expr) => return expr,
            Err(object) => object,
        };
        // `Function` value metadata (`prototype`, `name`, `length`).
        let object = match self.field_function_value(object, &fname, span) {
            Ok(expr) => return expr,
            Err(object) => object,
        };
        // The final receiver-type dispatch (instance fields/getters, dynamic
        // objects, proxies, expandos, `RegExp` property reads).
        self.field_dispatch(object, fname, field, span)
    }

    pub(in crate::check) fn check_index(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::Index { object, index, .. } = expr else {
            unreachable!()
        };
        // `Symbol[key]` with a runtime key: pick the well-known symbol by name.
        if matches!(object.as_ref(), ast::Expr::Ident(id) if self.text(id) == "Symbol" && cx.lookup("Symbol").is_none())
            && !matches!(index.as_ref(), ast::Expr::String { .. })
        {
            let key_hir = self.check_expr(cx, index);
            if !key_hir.ty.is_error() {
                let key_hir = self.to_string_for_parse(key_hir);
                let (slot, tmp) = self.synthetic_local(cx, Ty::String);
                let mut chain = ast::Expr::Unary {
                    op: ast::UnaryOp::Void,
                    operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                    span,
                };
                for well_known in [
                    "iterator",
                    "asyncIterator",
                    "hasInstance",
                    "toPrimitive",
                    "toStringTag",
                ] {
                    chain = ast::Expr::Conditional {
                        condition: Box::new(ast::Expr::Binary {
                            op: ast::BinaryOp::Eq,
                            lhs: Box::new(ast::Expr::Ident(tmp)),
                            rhs: Box::new(ast::Expr::String {
                                value: well_known.to_string(),
                                span,
                            }),
                            span,
                        }),
                        when_true: Box::new(ast::Expr::Field {
                            object: object.clone(),
                            field: ast::synthetic_ident(well_known),
                            span,
                        }),
                        when_false: Box::new(chain),
                        span,
                    };
                }
                let body = self.check_expr(cx, &chain);
                let ty = body.ty;
                return hir::Expr {
                    kind: hir::ExprKind::Sequence {
                        effect: Box::new(hir::Expr {
                            kind: hir::ExprKind::Assign {
                                slot,
                                value: Box::new(key_hir),
                            },
                            ty: Ty::String,
                            span,
                        }),
                        value: Box::new(body),
                    },
                    ty: if ty == Ty::Symbol { Ty::Any } else { ty },
                    span,
                };
            }
        }
        let object = self.check_expr(cx, object);
        // `re[Symbol.replace]` and friends read the shared RegExp.prototype slot.
        let object = if object.ty == Ty::RegExp && self.well_known_symbol_of_key(index).is_some() {
            match zun_natives::resolve("collections", "regexpPrototype") {
                Some((id, _)) => hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id,
                        args: Vec::new(),
                    },
                    ty: Ty::Any,
                    span,
                },
                None => object,
            }
        } else {
            object
        };
        // `str[i]`: ECMAScript canonical array indexing. A numeric index is
        // checked once here; a non-negative integer strictly inside the string
        // yields the one-character string, and a fractional, negative, or
        // out-of-range index yields `undefined` (distinct from `at`, which
        // counts from the end and truncates). The index is checked exactly once.
        if object.ty == Ty::String {
            let index_hir = self.check_expr(cx, index);
            if index_hir.ty == Ty::F64 || index_hir.ty.is_int() {
                let idx = if index_hir.ty == Ty::F64 {
                    index_hir
                } else {
                    let sp = index_hir.span;
                    hir::Expr {
                        kind: hir::ExprKind::Convert {
                            value: Box::new(index_hir),
                        },
                        ty: Ty::F64,
                        span: sp,
                    }
                };
                let Some((id, _)) = zun_natives::resolve("string", "charIndex") else {
                    self.error(span, "missing String intrinsic `charIndex`");
                    return self.poison(span);
                };
                return hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id,
                        args: vec![object, idx],
                    },
                    // `string | undefined`.
                    ty: Ty::Any,
                    span,
                };
            }
            // A non-numeric key keeps the prior dynamic `at` behavior, reusing
            // the already-checked index (no second `check_expr`): ToNumber is
            // applied inside the native.
            let Some((id, _)) = zun_natives::resolve("collections", "stringMethod") else {
                self.error(span, "missing collection intrinsic `stringMethod`");
                return self.poison(span);
            };
            let undefined = hir::Expr {
                kind: hir::ExprKind::Unary {
                    op: ast::UnaryOp::Void,
                    operand: Box::new(hir::Expr {
                        kind: hir::ExprKind::Number(0.0),
                        ty: Ty::F64,
                        span,
                    }),
                },
                ty: Ty::Any,
                span,
            };
            return hir::Expr {
                kind: hir::ExprKind::CallBuiltin {
                    id,
                    args: vec![
                        object,
                        hir::Expr {
                            kind: hir::ExprKind::String("at".to_string()),
                            ty: Ty::String,
                            span,
                        },
                        Self::box_to_any(index_hir),
                        undefined,
                    ],
                },
                ty: Ty::Any,
                span,
            };
        }
        if let ast::Expr::String { value: key, .. } = index.as_ref() {
            if let Ty::Instance(class) = object.ty {
                if let Some((field_slot, ty)) = self.field_of(class, key) {
                    return hir::Expr {
                        kind: hir::ExprKind::FieldGet {
                            object: Box::new(object),
                            class,
                            field_slot,
                        },
                        ty,
                        span,
                    };
                }
            }
        }
        if matches!(object.ty, Ty::Any | Ty::DynamicObject | Ty::Instance(_)) {
            let key = self.check_expr(cx, index);
            return hir::Expr {
                kind: hir::ExprKind::DynamicGetValue {
                    object: Box::new(object),
                    key: Box::new(key),
                },
                ty: Ty::Any,
                span,
            };
        }
        // `fn[key]`: a function is an object, so a computed key is an ordinary
        // property read, resolved by name at run time.
        if matches!(object.ty, Ty::Function(_)) {
            let key = self.check_expr(cx, index);
            return hir::Expr {
                kind: hir::ExprKind::DynamicGetValue {
                    object: Box::new(object),
                    key: Box::new(Self::box_to_any(key)),
                },
                ty: Ty::Any,
                span,
            };
        }
        if object.ty == Ty::Proxy {
            let key = self.check_expr(cx, index);
            return self.proxy_get(object, key, span);
        }
        // `view[i]` on a byte-buffer view (a Buffer / typed array) reads
        // one element, routed to the kind's `get` intrinsic.
        if let Ty::BufferView(kind) = object.ty {
            let mut index = self.check_expr(cx, index);
            coerce_numeric_literal(&mut index, Ty::Int(IntKind::U64));
            if index.ty == Ty::F64 {
                index = self.coerce_array_index(index);
            }
            if !index.ty.is_int() && !index.ty.is_error() {
                // A non-integer key (`view["1"]`, `view[any]`) follows
                // ToPropertyKey at run time.
                return hir::Expr {
                    kind: hir::ExprKind::DynamicGetValue {
                        object: Box::new(Self::box_to_any(object)),
                        key: Box::new(Self::box_to_any(index)),
                    },
                    ty: Ty::Any,
                    span,
                };
            }
            if let Some((native, ret, _)) = crate::typed_arrays::method(kind, "get") {
                if let Some((id, _)) = zun_natives::resolve("buffer", native) {
                    let read = hir::Expr {
                        kind: hir::ExprKind::CallBuiltin {
                            id,
                            args: vec![object, index],
                        },
                        ty: ret,
                        span,
                    };
                    // An element read is a JS `number` (f64) in TypeScript, so a
                    // `Float32Array` element and every integer element of at most
                    // 32 bits widen (exactly) to f64 at the boundary; a slot that
                    // demands an integer narrows it back for free. 64-bit elements
                    // are `bigint` in TypeScript and keep their integer type.
                    let widens = match ret {
                        Ty::F32 => true,
                        Ty::Int(k) => k.bits <= 32,
                        _ => false,
                    };
                    if widens {
                        return if ret == Ty::F32 {
                            hir::Expr {
                                kind: hir::ExprKind::Convert {
                                    value: Box::new(read),
                                },
                                ty: Ty::F64,
                                span,
                            }
                        } else {
                            widen_js_number(read)
                        };
                    }
                    return read;
                }
            }
            self.error(span, "missing buffer index intrinsic");
            return self.poison(span);
        }
        let mut index = self.check_expr(cx, index);
        // `map[Symbol.iterator]` / `set["size"]`: a Map or Set is an object, so
        // a non-integer key is an ordinary property read, resolved by name at
        // run time (the entry accessors, the iterator symbol, own properties).
        if matches!(object.ty, Ty::Map | Ty::Set | Ty::WeakMap | Ty::WeakSet)
            && matches!(index.ty, Ty::Symbol | Ty::Any | Ty::String)
        {
            return hir::Expr {
                kind: hir::ExprKind::DynamicGetValue {
                    object: Box::new(Self::box_to_any(object)),
                    key: Box::new(Self::box_to_any(index)),
                },
                ty: Ty::Any,
                span,
            };
        }
        coerce_numeric_literal(&mut index, Ty::INT);
        if object.ty == Ty::Array && matches!(index.ty, Ty::Any | Ty::DynamicObject) {
            return hir::Expr {
                kind: hir::ExprKind::DynamicGetValue {
                    object: Box::new(object),
                    key: Box::new(index),
                },
                ty: Ty::Any,
                span,
            };
        }
        // A symbol key (`arr[Symbol.iterator]`) is a property lookup, not a
        // numeric index: route it to the dynamic key path, which resolves the
        // array's symbol-keyed members (e.g. its iterator).
        if object.ty == Ty::Array && index.ty == Ty::Symbol {
            return hir::Expr {
                kind: hir::ExprKind::DynamicGetValue {
                    object: Box::new(object),
                    key: Box::new(Self::box_to_any(index)),
                },
                ty: Ty::Any,
                span,
            };
        }
        if object.ty != Ty::Array && !object.ty.is_error() {
            self.error(object.span, "indexing requires an Array");
        }
        let index = self.coerce_array_index(index);
        hir::Expr {
            kind: hir::ExprKind::ArrayGet {
                object: Box::new(object),
                index: Box::new(index),
            },
            ty: Ty::Any,
            span,
        }
    }
}
