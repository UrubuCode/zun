use crate::check::*;

impl Checker<'_> {
    /// Classes with runtime-decorated instance members run the
    /// instance-initializer / field-transform hooks on the new object.
    pub(in crate::check) fn wrap_hooked_new(
        &mut self,
        class_idx: u32,
        new: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        // A constructor that may return another object already yields `any`.
        if new.ty == Ty::Any {
            return new;
        }
        if self.hooked_classes.contains(&class_idx) {
            if let Some((init_id, _)) = zun_natives::resolve("collections", "classInstanceInit") {
                let boxed = hir::Expr {
                    kind: hir::ExprKind::BoxAny {
                        value: Box::new(new),
                    },
                    ty: Ty::Any,
                    span,
                };
                let hooked = hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id: init_id,
                        args: vec![boxed],
                    },
                    ty: Ty::Any,
                    span,
                };
                return hir::Expr {
                    kind: hir::ExprKind::Convert {
                        value: Box::new(hooked),
                    },
                    ty: Ty::Instance(class_idx),
                    span,
                };
            }
        }
        new
    }

    /// The receiver `super` is lowered through: `this` is a local in the method
    /// itself and a *capture* in a closure written inside it. `cx.lookup` only
    /// answers for locals, so every `super` form has to read both.
    pub(in crate::check) fn this_receiver(cx: &FunctionCx, span: Span) -> Option<hir::Expr> {
        if let Some(slot) = cx.lookup("this") {
            return Some(hir::Expr {
                ty: cx.locals[slot as usize],
                kind: hir::ExprKind::Local(slot),
                span,
            });
        }
        cx.captures.get("this").map(|capture| hir::Expr {
            kind: hir::ExprKind::CaptureLoad {
                environment_slot: capture.environment_slot,
                ty: capture.ty,
                mode: capture.mode,
            },
            ty: capture.ty,
            span,
        })
    }

    /// The name of class `class` when the program's source passes its prototype
    /// to `setPrototypeOf`. A relink spelled another way is not seen.
    fn relinked_class_name(&self, class: u32) -> Option<String> {
        let name = self
            .classes_by_name
            .iter()
            .find(|(_, &index)| index == class)
            .map(|(name, _)| name.split('#').next().unwrap_or(name).to_string())?;
        // The built-in classes are never relinked this way.
        if self.classes[class as usize].span_start >= self.prelude_start {
            return None;
        }
        let own = &self.source[..self.source.len().min(self.prelude_start as usize)];
        own.contains(&format!("setPrototypeOf({name}.prototype"))
            .then_some(name)
    }

    /// Lower `super.method(args)` (`method = Some(name)`) and `super(args)`
    /// (`method = None`, constructor chaining). Both become a *direct*
    /// (non-virtual) call to the base class's implementation with `this` as the
    /// receiver, so an override in the current class is bypassed.
    ///
    /// The base method is found by walking the `base` chain from the enclosing
    /// class's base. `super(...)` is only legal inside a `constructor`; when no
    /// ancestor declares a `constructor`, `super()` with no arguments is a
    /// no-op (the instance already holds its field defaults) and `super(args)`
    /// is an error.
    pub(in crate::check) fn check_super_call(
        &mut self,
        cx: &mut FunctionCx,
        method: Option<&ast::Name>,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        if method.is_some() {
            return self.check_super_dispatch(cx, method, args, span);
        }
        let call = match self.check_super_spread(cx, args, span) {
            Some(call) => call,
            None => self.check_super_dispatch(cx, None, args, span),
        };
        // Counted after the arguments: `super(this.x)` is still too early.
        self.super_calls += 1;
        call
    }

    /// The call that throws the ReferenceError of an unbound `this`, or
    /// `None` in a compilation without the prelude.
    pub(in crate::check) fn this_before_super_error(&self, span: Span) -> Option<hir::Expr> {
        let &func = self.by_name.get("__zunThisBeforeSuper")?;
        Some(hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args: Vec::new(),
            },
            ty: Ty::Any,
            span,
        })
    }

    /// `super(a, ...xs)` whose spread reaches into the base constructor's
    /// declared parameters (§13.3.8.1 ArgumentListEvaluation). The list is
    /// built once and the parameters read out of it. `None` when the direct
    /// call already handles the shape, or when a parameter it would fill is
    /// typed (a dynamic element cannot fill a typed slot).
    fn check_super_spread(
        &mut self,
        cx: &mut FunctionCx,
        args: &[ast::Expr],
        span: Span,
    ) -> Option<hir::Expr> {
        let first_spread = args
            .iter()
            .position(|arg| matches!(arg, ast::Expr::Spread { .. }))?;
        let base = self.classes[cx.this_class? as usize].base?;
        let func = self.method_of(base, "constructor")?;
        let signature = &self.signatures[func as usize];
        // `params` and `rest_param` both count the receiver.
        let rest = signature.rest_param.is_some();
        let fixed = signature
            .rest_param
            .unwrap_or(signature.params.len())
            .checked_sub(1)?;
        if rest && first_spread >= fixed {
            return None;
        }
        if signature.params.iter().skip(1).take(fixed).any(|ty| *ty != Ty::Any) {
            return None;
        }
        let elements = args
            .iter()
            .map(|arg| match arg {
                ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                other => ast::ArrayElement::Expr(other.clone()),
            })
            .collect();
        let mut list = self.check_expr(cx, &ast::Expr::ArrayLiteral { elements, span });
        self.box_function_array_elements(&mut list);
        let list_ty = list.ty;
        let name = "__zunSuperArgs";
        let slot = cx.declare(name, list_ty);
        let read = || Box::new(ast::Expr::Ident(ast::synthetic_ident(name)));
        let number = |value: usize| ast::Expr::Number {
            value: value as f64,
            span,
        };
        let mut forwarded: Vec<ast::Expr> = (0..fixed)
            .map(|index| ast::Expr::Index {
                object: read(),
                index: Box::new(number(index)),
                span,
            })
            .collect();
        if rest {
            forwarded.push(ast::Expr::Spread {
                expr: Box::new(ast::Expr::MethodCall {
                    receiver: read(),
                    method: ast::synthetic_ident("slice"),
                    args: vec![number(fixed)],
                    span,
                }),
                span,
            });
        }
        let call = self.check_super_dispatch(cx, None, &forwarded, span);
        Some(hir::Expr {
            ty: call.ty,
            span,
            kind: hir::ExprKind::Sequence {
                effect: Box::new(hir::Expr {
                    kind: hir::ExprKind::Assign {
                        slot,
                        value: Box::new(list),
                    },
                    ty: list_ty,
                    span,
                }),
                value: Box::new(call),
            },
        })
    }

    fn check_super_dispatch(
        &mut self,
        cx: &mut FunctionCx,
        method: Option<&ast::Name>,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        if cx.this_class.is_none() {
            if let (Some(class), Some(method)) = (self.cur_static_class, method) {
                return self.check_static_super_call(cx, class, method, args, span);
            }
        }
        let Some(this_class) = cx.this_class else {
            self.error(span, "`super` is only valid inside a class method");
            return self.poison(span);
        };
        let Some(base) = self.classes[this_class as usize].base else {
            if self.classes[this_class as usize].dynamic_base {
                // A base that is only a value at run time (a mixin result) is
                // not modelled: the class is compiled base-less, so there is
                // nothing for `super` to reach. This used to evaluate the
                // arguments and return `Null`, which made the constructor
                // silently skip the base -- a mixin answered `M<null>` with
                // `instanceof` false and the base's fields undefined instead
                // of failing. Say so at compile time rather than lie at run
                // time. A class over a run-time base that never names `super`
                // still compiles.
                for argument in args {
                    self.check_expr(cx, argument);
                }
                self.error(
                    span,
                    "`super` is not supported in a class whose base class is a run-time value \
                     (a mixin); the base is not modelled, so the call cannot reach it",
                );
                return self.poison(span);
            }
            self.error(
                span,
                "`super` used in a class that has no base class (no `extends`)",
            );
            return self.poison(span);
        };
        if method.is_none() && !cx.is_constructor {
            self.error(span, "`super(...)` is only valid inside a constructor");
            return self.poison(span);
        }
        // A native-backed constructor chains on its typed construction shell;
        // everything else (and every `super.m(...)`) uses `this`.
        let native_shell = if method.is_none() {
            cx.lookup(NATIVE_SHELL_LOCAL)
        } else {
            None
        };
        let this_expr = match native_shell {
            Some(shell) => hir::Expr {
                ty: cx.locals[shell as usize],
                kind: hir::ExprKind::Local(shell),
                span,
            },
            None => match Self::this_receiver(cx, span) {
                Some(receiver) => receiver,
                None => {
                    self.error(span, "`super` is not supported inside a closure");
                    return self.poison(span);
                }
            },
        };
        let (mname, mspan) = match method {
            Some(m) => (self.text(m).to_string(), m.span),
            None => ("constructor".to_string(), span),
        };
        // §13.3.7.3 GetSuperBase reads the home object's prototype at every
        // call. A program that relinks this class's prototype therefore gets the
        // dynamic lookup instead of the direct call to the declared base.
        if method.is_some() {
            if let Some(own) = self.relinked_class_name(this_class) {
                let elements = args
                    .iter()
                    .map(|arg| match arg {
                        ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                        other => ast::ArrayElement::Expr(other.clone()),
                    })
                    .collect();
                let prototype = ast::Expr::Field {
                    object: Box::new(ast::Expr::Ident(ast::synthetic_ident(&own))),
                    field: ast::synthetic_ident("prototype"),
                    span,
                };
                let found = ast::Expr::Field {
                    object: Box::new(ast::Expr::MethodCall {
                        receiver: Box::new(ast::Expr::Ident(ast::synthetic_ident("Object"))),
                        method: ast::synthetic_ident("getPrototypeOf"),
                        args: vec![prototype],
                        span,
                    }),
                    field: ast::synthetic_ident(&mname),
                    span,
                };
                return self.check_expr(
                    cx,
                    &ast::Expr::MethodCall {
                        receiver: Box::new(found),
                        method: ast::synthetic_ident("apply"),
                        args: vec![
                            ast::Expr::Ident(ast::synthetic_ident("this")),
                            ast::Expr::ArrayLiteral { elements, span },
                        ],
                        span,
                    },
                );
            }
        }
        let replaced_on = (method.is_some() && self.is_replaced_method(base, &mname))
            .then(|| self.classes[this_class as usize].base_name.clone())
            .flatten();
        let declared = self.method_of(base, &mname);
        let Some(func) = declared.filter(|_| replaced_on.is_none()) else {
            // `super.m(...)` in a native-backed class reaches the prototype
            // method of the built-in itself, called on the native `this`; a
            // method the program replaces is read off the base's prototype too.
            let native = self.native_base_of(this_class).map(str::to_string);
            if let (Some(_), Some(native)) = (method, replaced_on.or(native)) {
                // `apply` with one argument array, so spread arguments flatten.
                let elements = args
                    .iter()
                    .map(|arg| match arg {
                        ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                        other => ast::ArrayElement::Expr(other.clone()),
                    })
                    .collect();
                let call_args = vec![
                    ast::Expr::Ident(ast::synthetic_ident("this")),
                    ast::Expr::ArrayLiteral { elements, span },
                ];
                let builtin_method = ast::Expr::Field {
                    object: Box::new(ast::Expr::Field {
                        object: Box::new(ast::Expr::Ident(ast::synthetic_ident(&native))),
                        field: ast::synthetic_ident("prototype"),
                        span,
                    }),
                    field: ast::synthetic_ident(&mname),
                    span,
                };
                return self.check_expr(
                    cx,
                    &ast::Expr::MethodCall {
                        receiver: Box::new(builtin_method),
                        method: ast::synthetic_ident("apply"),
                        args: call_args,
                        span,
                    },
                );
            }
            if method.is_none() {
                if !args.is_empty() {
                    self.error(
                        span,
                        "base class has no constructor; `super(...)` takes no arguments",
                    );
                    return self.poison(span);
                }
                return hir::Expr {
                    kind: hir::ExprKind::Null,
                    ty: Ty::Void,
                    span,
                };
            }
            self.error(mspan, format!("no method `{mname}` on the base class"));
            return self.poison(span);
        };
        if self.signatures[func as usize].is_static {
            self.error(
                mspan,
                format!("static method `{mname}` must be called through its class"),
            );
            return self.poison(span);
        }
        if let Some(rest_slot) = self.signatures[func as usize].rest_param {
            // The arguments from the rest position on are gathered (spreads
            // flattened) into one array passed as the last argument, exactly as
            // `new C(...)` does for a rest-parameter constructor.
            let (param_tys, return_ty, optional_count) = {
                let sig = &self.signatures[func as usize];
                (sig.params.clone(), sig.return_ty, sig.optional_count)
            };
            let fixed = rest_slot - 1;
            if args.len() < fixed.saturating_sub(optional_count)
                || args[..args.len().min(fixed)]
                    .iter()
                    .any(|a| matches!(a, ast::Expr::Spread { .. }))
            {
                self.error(
                    span,
                    format!("`{mname}` expects at least {fixed} fixed argument(s) before its rest parameter"),
                );
                return self.poison(span);
            }
            let mut call_args = vec![this_expr];
            for arg in args.iter().take(fixed) {
                call_args.push(self.check_expr(cx, arg));
            }
            while call_args.len() < fixed + 1 {
                let expected = param_tys[call_args.len()];
                call_args.push(default_args::missing_arg(expected, span));
            }
            let elements = args
                .iter()
                .skip(fixed)
                .map(|arg| match arg {
                    ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                    other => ast::ArrayElement::Expr(other.clone()),
                })
                .collect();
            let mut rest_array = self.check_expr(cx, &ast::Expr::ArrayLiteral { elements, span });
            self.box_function_array_elements(&mut rest_array);
            call_args.push(rest_array);
            let written = default_args::written_arguments(args);
            self.announce_argument_count(func, &mut call_args, written);
            for (arg, &expected) in call_args.iter_mut().zip(&param_tys).skip(1).take(fixed) {
                coerce_numeric_literal(arg, expected);
                if !expected.is_error()
                    && !arg.ty.is_error()
                    && !self.is_assignable(arg.ty, expected)
                {
                    self.error(
                        arg.span,
                        format!("argument type {:?} does not match {expected:?}", arg.ty),
                    );
                }
            }
            let call = hir::Expr {
                kind: hir::ExprKind::StaticCall {
                    func,
                    args: call_args,
                },
                ty: return_ty,
                span,
            };
            return self.finish_native_super(cx, call, native_shell, span);
        }
        if args.iter().any(|a| matches!(a, ast::Expr::Spread { .. })) {
            self.error(
                span,
                "`super` calls do not support a spread argument unless the base takes a rest parameter",
            );
            return self.poison(span);
        }
        let (param_tys, return_ty, optional_count, signature_name) = {
            let sig = &self.signatures[func as usize];
            (
                sig.params.clone(),
                sig.return_ty,
                sig.optional_count,
                sig.name.clone(),
            )
        };
        let mut call_args = vec![this_expr];
        for a in args {
            call_args.push(self.check_expr(cx, a));
        }
        let max = param_tys.len();
        let min = max.saturating_sub(optional_count);
        // `this` is always there to carry the dropped effects.
        let _ = self.drop_extra_args(cx, &mut call_args, max);
        if call_args.len() < min {
            self.error(
                span,
                format!(
                    "`{mname}` expects {} to {} argument(s), found {}",
                    min - 1,
                    max - 1,
                    call_args.len() - 1
                ),
            );
            return self.poison(span);
        }
        let sig = Signature {
            name: signature_name,
            params: param_tys.clone(),
            return_ty,
            optional_count,
default_count: 0,
            rest_param: None,
            is_generator: self.signatures[func as usize].is_generator,
            is_static: false,
        };
        self.pad_default_args(&mut call_args, &sig, span);
        for (arg, &expected) in call_args.iter_mut().zip(&param_tys).skip(1) {
            coerce_numeric_literal(arg, expected);
            if !expected.is_error() && !arg.ty.is_error() && !self.is_assignable(arg.ty, expected) {
                self.error(
                    arg.span,
                    format!("argument type {:?} does not match {expected:?}", arg.ty),
                );
            }
        }
        let call = hir::Expr {
            kind: hir::ExprKind::StaticCall {
                func,
                args: call_args,
            },
            ty: return_ty,
            span,
        };
        self.finish_native_super(cx, call, native_shell, span)
    }

    /// After `super(...)` returns in a native-backed constructor, `this` becomes
    /// the native value the carrier root created (it carries the class
    /// prototype), and the declared field values of the shell move onto it as
    /// own properties. `shell` is `None` everywhere else, and the call is
    /// returned unchanged.
    fn finish_native_super(
        &mut self,
        cx: &mut FunctionCx,
        call: hir::Expr,
        shell: Option<hir::LocalSlot>,
        span: Span,
    ) -> hir::Expr {
        let (Some(shell), Some(this_slot)) = (shell, cx.lookup("this")) else {
            return call;
        };
        let Some(adopted) = self.native_adopt_expr(
            hir::Expr {
                ty: cx.locals[shell as usize],
                kind: hir::ExprKind::Local(shell),
                span,
            },
            span,
        ) else {
            return call;
        };
        hir::Expr {
            kind: hir::ExprKind::Sequence {
                effect: Box::new(call),
                value: Box::new(hir::Expr {
                    kind: hir::ExprKind::Assign {
                        slot: this_slot,
                        value: Box::new(adopted),
                    },
                    ty: Ty::Any,
                    span,
                }),
            },
            ty: Ty::Any,
            span,
        }
    }

    /// `__zunNativeAdopt(shell)`: the native value behind a construction shell,
    /// with the declared fields of the shell installed on it.
    pub(in crate::check) fn native_adopt_expr(
        &mut self,
        shell: hir::Expr,
        span: Span,
    ) -> Option<hir::Expr> {
        let Some(&func) = self.by_name.get("__zunNativeAdopt") else {
            self.error(span, "the prelude helper `__zunNativeAdopt` is missing");
            return None;
        };
        Some(hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args: vec![Self::box_to_any(shell)],
            },
            ty: Ty::Any,
            span,
        })
    }

    /// `super.m(args)` inside a static method of `class`: a direct call of the
    /// base class's static `m`, with the current `this` (the receiving class
    /// value) forwarded as its hidden first parameter.
    pub(in crate::check) fn check_static_super_call(
        &mut self,
        cx: &mut FunctionCx,
        class: u32,
        method: &ast::Name,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        let Some(base) = self.classes[class as usize].base else {
            self.error(
                span,
                "`super` used in a class that has no base class (no `extends`)",
            );
            return self.poison(span);
        };
        let mname = self.text(method).to_string();
        let Some(func) = self.method_of(base, &mname) else {
            self.error(
                method.span,
                format!("no static method `{mname}` on the base class"),
            );
            return self.poison(span);
        };
        if !self.signatures[func as usize].is_static {
            self.error(
                method.span,
                format!("`{mname}` is not a static method of the base class"),
            );
            return self.poison(span);
        }
        let hidden_class = self.static_this.contains_key(&func);
        let (param_tys, return_ty, optional_count, signature_name) = {
            let sig = &self.signatures[func as usize];
            (
                sig.params[hidden_class as usize..].to_vec(),
                sig.return_ty,
                sig.optional_count,
                sig.name.clone(),
            )
        };
        let mut call_args: Vec<hir::Expr> = args.iter().map(|a| self.check_expr(cx, a)).collect();
        let extra = self.drop_extra_args(cx, &mut call_args, param_tys.len());
        if call_args.len() < param_tys.len().saturating_sub(optional_count) {
            self.error(
                span,
                format!(
                    "`{mname}` expects {} argument(s), found {}",
                    param_tys.len(),
                    call_args.len()
                ),
            );
            return self.poison(span);
        }
        let sig = Signature {
            name: signature_name,
            params: param_tys.clone(),
            return_ty,
            optional_count,
default_count: 0,
            rest_param: None,
            is_generator: false,
            is_static: true,
        };
        self.pad_default_args(&mut call_args, &sig, span);
        for (arg, &expected) in call_args.iter_mut().zip(&param_tys) {
            coerce_numeric_literal(arg, expected);
        }
        if hidden_class {
            let Some(this_slot) = cx.lookup("this") else {
                self.error(span, "`super` is not supported inside this closure");
                return self.poison(span);
            };
            call_args.insert(
                0,
                hir::Expr {
                    ty: cx.locals[this_slot as usize],
                    kind: hir::ExprKind::Local(this_slot),
                    span,
                },
            );
        }
        let call = hir::Expr {
            kind: hir::ExprKind::StaticCall {
                func,
                args: call_args,
            },
            ty: return_ty,
            span,
        };
        default_args::run_all_before(extra, call)
    }

    /// What a slot of an instance holds when no initializer runs for it: the
    /// typed zero, or `undefined` for an `any` slot.
    pub(in crate::check) fn unset_slot_value(field_ty: Ty, span: Span) -> hir::Expr {
        match field_ty {
            Ty::Int(_) | Ty::Float(_) => hir::Expr {
                kind: hir::ExprKind::Number(0.0),
                ty: Ty::F64,
                span,
            },
            Ty::Boolean => hir::Expr {
                kind: hir::ExprKind::Boolean(false),
                ty: Ty::Boolean,
                span,
            },
            Ty::String => hir::Expr {
                kind: hir::ExprKind::String(String::new()),
                ty: Ty::String,
                span,
            },
            // `undefined`: a missing key on an empty dynamic object.
            Ty::Any => hir::Expr {
                kind: hir::ExprKind::DynamicGet {
                    object: Box::new(hir::Expr {
                        kind: hir::ExprKind::DynamicObjectLiteral {
                            entries: Vec::new(),
                        },
                        ty: Ty::DynamicObject,
                        span,
                    }),
                    name: "undefined".to_string(),
                },
                ty: Ty::Any,
                span,
            },
            other => hir::Expr {
                kind: hir::ExprKind::Null,
                ty: other,
                span,
            },
        }
    }

    /// Lower `new C(args)` for a class that declares `constructor(...)`.
    /// Fields are allocated at their default initializer (or the typed zero);
    /// the constructor then runs with `this` = the instance. Arguments are
    /// checked against the constructor's parameters (arity, optional
    /// parameters, types), not the field list.
    pub(in crate::check) fn check_new_with_constructor(
        &mut self,
        cx: &mut FunctionCx,
        class_idx: u32,
        name: &str,
        ctor: u32,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        let fields = self.full_fields(class_idx);
        let initializers = self.full_initializers(class_idx);
        let mut defaults: Vec<hir::Expr> = Vec::with_capacity(fields.len());
        for (slot, (_, field_ty, is_static, _)) in fields.iter().enumerate() {
            let field_ty = *field_ty;
            // A typed field declared without an initializer (`id: number;`) carries the
            // implicit `void 0`; it takes the type's zero value instead. A static
            // slot lives in the class, not the instance: its initializer (and the
            // synthetic one of a `static {}` block) ran at class definition.
            let initializer = initializers
                .get(slot)
                .and_then(|init| init.as_ref())
                .filter(|init| {
                    !*is_static
                        && (field_ty == Ty::Any
                            || !matches!(
                                init.as_ref(),
                                ast::Expr::Unary {
                                    op: ast::UnaryOp::Void,
                                    ..
                                }
                            ))
                });
            let mut value = match initializer {
                Some(init) => {
                    let init = init.clone();
                    self.check_expr(cx, &init)
                }
                None => Self::unset_slot_value(field_ty, span),
            };
            coerce_numeric_literal(&mut value, field_ty);
            defaults.push(value);
        }

        // A constructor that can `return <expr>` hands back a possibly different
        // object, so the `new` expression is dynamic (`any`) and carries a scratch
        // local for the swap.
        let result_slot = (self.signatures[ctor as usize].return_ty == Ty::Any)
            .then(|| self.synthetic_local(cx, Ty::Any).0);
        let new_ty = if result_slot.is_some() {
            Ty::Any
        } else {
            Ty::Instance(class_idx)
        };
        let (param_tys, optional_count, rest_param, sig_name) = {
            let sig = &self.signatures[ctor as usize];
            (
                sig.params.clone(),
                sig.optional_count,
                sig.rest_param,
                sig.name.clone(),
            )
        };
        if let Some(rest_slot) = rest_param {
            // The arguments from the rest position on are gathered (spreads
            // flattened) into one array passed as the last constructor argument.
            let fixed = rest_slot - 1;
            if args.len() < fixed.saturating_sub(optional_count)
                || args[..args.len().min(fixed)]
                    .iter()
                    .any(|a| matches!(a, ast::Expr::Spread { .. }))
            {
                self.error(
                    span,
                    format!(
                        "`{}` constructor expects at least {fixed} fixed argument(s)",
                        Self::display_name(name)
                    ),
                );
                return self.poison(span);
            }
            let mut call_args: Vec<hir::Expr> = Vec::new();
            for arg in args.iter().take(fixed) {
                call_args.push(self.check_expr(cx, arg));
            }
            while call_args.len() < fixed {
                let expected = param_tys[call_args.len() + 1];
                call_args.push(default_args::missing_arg(expected, span));
            }
            let elements = args
                .iter()
                .skip(fixed)
                .map(|arg| match arg {
                    ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                    other => ast::ArrayElement::Expr(other.clone()),
                })
                .collect();
            let mut rest_array = self.check_expr(cx, &ast::Expr::ArrayLiteral { elements, span });
            self.box_function_array_elements(&mut rest_array);
            call_args.push(rest_array);
            let written = default_args::written_arguments(args);
            self.announce_argument_count(ctor, &mut call_args, written);
            for (arg, &expected) in call_args.iter_mut().zip(&param_tys[1..]).take(fixed) {
                coerce_numeric_literal(arg, expected);
                if !expected.is_error()
                    && !arg.ty.is_error()
                    && !self.is_assignable(arg.ty, expected)
                {
                    self.error(
                        arg.span,
                        format!("argument type {:?} does not match {expected:?}", arg.ty),
                    );
                }
            }
            return hir::Expr {
                kind: hir::ExprKind::NewWithConstructor {
                    class: class_idx,
                    defaults,
                    func: ctor,
                    args: call_args,
                    result_slot,
                },
                ty: new_ty,
                span,
            };
        }
        // param_tys[0] is `this`.
        let max = param_tys.len() - 1;
        // Extra arguments beyond the declared parameters are evaluated for
        // their effects and then ignored, as in JS.
        let (args, extra_args) =
            if args.len() > max && !args.iter().any(|a| matches!(a, ast::Expr::Spread { .. })) {
                args.split_at(max)
            } else {
                (args, &args[0..0])
            };
        let min = max.saturating_sub(optional_count);
        // A missing `any` parameter reads as `undefined` (JS passes fewer arguments freely).
        let padded: Vec<ast::Expr>;
        let args = if args.len() < min
            && !args.iter().any(|a| matches!(a, ast::Expr::Spread { .. }))
            && param_tys[1 + args.len()..=min]
                .iter()
                .all(|ty| *ty == Ty::Any)
        {
            let mut extended = args.to_vec();
            while extended.len() < min {
                extended.push(ast::Expr::Unary {
                    op: ast::UnaryOp::Void,
                    operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                    span,
                });
            }
            padded = extended;
            &padded[..]
        } else {
            args
        };
        let mut call_args: Vec<hir::Expr> = args.iter().map(|a| self.check_expr(cx, a)).collect();
        if call_args.len() < min || call_args.len() > max {
            self.error(
                span,
                format!(
                    "`{name}` constructor expects {min} to {max} argument(s), found {}",
                    call_args.len()
                ),
            );
            return self.poison(span);
        }
        let sig = Signature {
            name: sig_name,
            params: param_tys[1..].to_vec(),
            return_ty: Ty::Void,
            optional_count,
            default_count: 0,
            rest_param: None,
            is_generator: false,
            is_static: false,
        };
        self.pad_default_args(&mut call_args, &sig, span);
        for (arg, &expected) in call_args.iter_mut().zip(&param_tys[1..]) {
            coerce_numeric_literal(arg, expected);
            if !expected.is_error() && !arg.ty.is_error() && !self.is_assignable(arg.ty, expected) {
                self.error(
                    arg.span,
                    format!("argument type {:?} does not match {expected:?}", arg.ty),
                );
            }
        }
        let mut result = hir::Expr {
            kind: hir::ExprKind::NewWithConstructor {
                class: class_idx,
                defaults,
                func: ctor,
                args: call_args,
                result_slot,
            },
            ty: new_ty,
            span,
        };
        for extra in extra_args {
            let effect = self.check_expr(cx, extra);
            let ty = result.ty;
            result = hir::Expr {
                kind: hir::ExprKind::Sequence {
                    effect: Box::new(effect),
                    value: Box::new(result),
                },
                ty,
                span,
            };
        }
        result
    }

    /// Lower `new Error(message, { cause })` (and its subclasses) to a `New`
    /// node, bridging the ECMAScript `(message, options)` constructor shape onto
    /// Zun's one-argument-per-field object model. The arguments are rebuilt in
    /// slot order: `message` from arg0 (empty string when omitted), `cause` from
    /// the options object's `.cause` (`undefined` when no options object), and
    /// every other field (e.g. `stackFrames`) from its declared initializer.
    ///
    /// The `cause` field is `any`, carried by the frozen-layout `any`-field
    /// side table; absent and present are distinguished by `undefined` vs. the
    /// read value. Construction allocates and reads a dynamic object, so it runs
    /// on the Tier-0 interpreter (the `any` field keeps the method off the JIT
    /// allowlist), matching the throwing/dynamic nature of Error values.
    pub(in crate::check) fn check_error_new(
        &mut self,
        cx: &mut FunctionCx,
        class_idx: u32,
        name: &str,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        // Arguments beyond the message and the options object are ignored.
        let args = &args[..args.len().min(2)];
        // `message`: arg0, defaulting to the empty string (JS `new Error()`).
        let mut message = match args.first() {
            Some(arg) => self.check_expr(cx, arg),
            None => hir::Expr {
                kind: hir::ExprKind::String(String::new()),
                ty: Ty::String,
                span,
            },
        };
        // `hasMessage`: whether a message other than `undefined` was passed,
        // which is exactly when the error owns a `message` property
        // (`new Error("")` does; `new Error()` does not). A statically typed
        // string answers at compile time and a plain identifier is probed at
        // run time; any other dynamic expression keeps the field default, and
        // the reflection floor still reports a non-empty message as own.
        let mut has_message: Option<hir::Expr> = match args.first() {
            Some(_) if message.ty == Ty::String => Some(hir::Expr {
                kind: hir::ExprKind::Boolean(true),
                ty: Ty::Boolean,
                span,
            }),
            Some(arg @ ast::Expr::Ident(_)) => {
                match self.by_name.get("__zunErrorHasMessage").copied() {
                    Some(func) => {
                        let probed = self.check_expr(cx, arg);
                        Some(hir::Expr {
                            kind: hir::ExprKind::Call {
                                func,
                                args: vec![Self::box_to_any(probed)],
                            },
                            ty: Ty::Boolean,
                            span,
                        })
                    }
                    None => None,
                }
            }
            _ => None,
        };
        // A message whose static type is not `string` follows JS `ToString` (`undefined`
        // means no message) instead of an unchecked unbox to `string`.
        if message.ty != Ty::String && !message.ty.is_error() {
            if let Some(func) = self.by_name.get("__zunErrorMessage").copied() {
                message = hir::Expr {
                    kind: hir::ExprKind::Call {
                        func,
                        args: vec![Self::box_to_any(message)],
                    },
                    ty: Ty::String,
                    span,
                };
            }
        }
        coerce_numeric_literal(&mut message, Ty::String);
        if !message.ty.is_error() && !self.is_assignable(message.ty, Ty::String) {
            self.error(message.span, format!("`{name}` message must be a string"));
        }
        // `cause` = `options.cause` (a missing key reads back as `undefined`).
        // A nullish options argument (`new Error("m", null)`) yields
        // `undefined` through an optional-chain guard instead of a TypeError.
        let cause = match args.get(1) {
            Some(arg) => {
                let guarded = ast::Expr::OptionalChain {
                    object: Box::new(arg.clone()),
                    body: Box::new(ast::Expr::Field {
                        object: Box::new(ast::Expr::ChainRoot { depth: 0, span }),
                        field: ast::synthetic_ident("cause"),
                        span,
                    }),
                    span,
                };
                let checked = self.check_expr(cx, &guarded);
                if checked.ty == Ty::Any || checked.ty.is_error() {
                    checked
                } else {
                    hir::Expr {
                        kind: hir::ExprKind::BoxAny {
                            value: Box::new(checked),
                        },
                        ty: Ty::Any,
                        span,
                    }
                }
            }
            None => hir::Expr {
                kind: hir::ExprKind::DynamicGet {
                    object: Box::new(hir::Expr {
                        kind: hir::ExprKind::DynamicObjectLiteral {
                            entries: Vec::new(),
                        },
                        ty: Ty::DynamicObject,
                        span,
                    }),
                    name: "cause".to_string(),
                },
                ty: Ty::Any,
                span,
            },
        };
        // `hasCause`: whether the options object carries the `cause` key. An
        // object literal with static keys answers at compile time; a plain
        // identifier is probed at run time; any other (possibly impure)
        // expression keeps the field default (`cause !== undefined` still
        // reports presence).
        let mut has_cause: Option<hir::Expr> = match args.get(1) {
            Some(ast::Expr::ObjectLiteral { properties, .. }) => {
                let mut keys = Vec::new();
                let mut simple = true;
                for member in properties {
                    match member {
                        ast::ObjectMember::Property(p) => match &p.key {
                            ast::PropertyKey::Ident(n) => keys.push(self.text(n).to_string()),
                            ast::PropertyKey::String { value, .. } => keys.push(value.clone()),
                            _ => simple = false,
                        },
                        _ => simple = false,
                    }
                }
                simple.then(|| hir::Expr {
                    kind: hir::ExprKind::Boolean(keys.iter().any(|k| k == "cause")),
                    ty: Ty::Boolean,
                    span,
                })
            }
            Some(arg @ ast::Expr::Ident(_)) => {
                match self.by_name.get("__zunErrorHasCause").copied() {
                    Some(func) => {
                        let options = self.check_expr(cx, arg);
                        Some(hir::Expr {
                            kind: hir::ExprKind::Call {
                                func,
                                args: vec![Self::box_to_any(options)],
                            },
                            ty: Ty::Boolean,
                            span,
                        })
                    }
                    None => None,
                }
            }
            _ => None,
        };
        // Assemble the constructor arguments in field-slot order.
        let fields = self.full_fields(class_idx);
        let initializers = self.full_initializers(class_idx);
        let mut message = Some(message);
        let mut cause = Some(cause);
        let mut new_args: Vec<hir::Expr> = Vec::with_capacity(fields.len());
        for (slot, (fname, _, _, _)) in fields.iter().enumerate() {
            let arg = match fname.as_str() {
                "message" => message.take().unwrap_or_else(|| self.poison(span)),
                "cause" => cause.take().unwrap_or_else(|| self.poison(span)),
                "hasCause" if has_cause.is_some() => has_cause.take().unwrap(),
                "hasMessage" if has_message.is_some() => has_message.take().unwrap(),
                _ => match initializers.get(slot).and_then(|init| init.as_ref()) {
                    Some(init) => {
                        let init = init.clone();
                        self.check_expr(cx, &init)
                    }
                    None => {
                        self.error(span, format!("`{name}` field `{fname}` has no initializer"));
                        self.poison(span)
                    }
                },
            };
            new_args.push(arg);
        }
        hir::Expr {
            kind: hir::ExprKind::New {
                class: class_idx,
                args: new_args,
            },
            ty: Ty::Instance(class_idx),
            span,
        }
    }

    /// `new ArrayBuffer(length)` or `new ArrayBuffer(length, { maxByteLength })`.
    /// Without the options bag the buffer is fixed-length (`bufferNew`); with a
    /// `maxByteLength` it is resizable (`bufferResizableNew`, ES2024).
    pub(in crate::check) fn check_array_buffer_new(
        &mut self,
        cx: &mut FunctionCx,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        if args.is_empty() || args.len() > 2 {
            self.error(
                span,
                "`ArrayBuffer` expects a length and an optional options object",
            );
            return self.poison(span);
        }
        let mut length = self.check_expr(cx, &args[0]);
        coerce_numeric_literal(&mut length, Ty::INT);
        if !length.ty.is_int() {
            self.error(length.span, "ArrayBuffer length must be an integer");
        }
        // The optional second argument is `{ maxByteLength: <expr> }`, which
        // marks the buffer resizable. Only `maxByteLength` is read; the bag is
        // otherwise an object literal like any other.
        let max = if let Some(options) = args.get(1) {
            match options {
                ast::Expr::ObjectLiteral { properties, .. } => {
                    let found = properties.iter().find_map(|member| match member {
                        ast::ObjectMember::Property(property)
                            if property.kind == ast::PropertyKind::Init =>
                        {
                            let matches = match &property.key {
                                ast::PropertyKey::Ident(name) => self.text(name) == "maxByteLength",
                                ast::PropertyKey::String { value, .. } => value == "maxByteLength",
                                _ => false,
                            };
                            matches.then_some(property)
                        }
                        _ => None,
                    });
                    match found {
                        Some(property) => {
                            let mut value = self.check_expr(cx, &property.value);
                            coerce_numeric_literal(&mut value, Ty::INT);
                            if !value.ty.is_int() {
                                self.error(value.span, "`maxByteLength` must be an integer");
                            }
                            Some(value)
                        }
                        None => {
                            self.error(
                                options.span(),
                                "`ArrayBuffer` options object must have a `maxByteLength`",
                            );
                            return self.poison(span);
                        }
                    }
                }
                other => {
                    self.error(
                        other.span(),
                        "`ArrayBuffer` second argument must be an options object",
                    );
                    return self.poison(span);
                }
            }
        } else {
            None
        };
        let (native, call_args) = match max {
            Some(max) => ("bufferResizableNew", vec![length, max]),
            None => ("bufferNew", vec![length]),
        };
        let Some((id, _)) = zun_natives::resolve("buffer", native) else {
            self.error(span, "missing ArrayBuffer intrinsic");
            return self.poison(span);
        };
        hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: call_args,
            },
            ty: Ty::Buffer,
            span,
        }
    }
}
