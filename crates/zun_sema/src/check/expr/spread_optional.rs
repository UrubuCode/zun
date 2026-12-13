use crate::check::*;

/// Whether an argument list spreads an iterable.
pub(super) fn has_spread(args: &[ast::Expr]) -> bool {
    args.iter().any(|arg| matches!(arg, ast::Expr::Spread { .. }))
}

/// `(expr as any)`.
fn as_any(expr: &ast::Expr) -> ast::Expr {
    ast::Expr::Cast {
        expr: Box::new(expr.clone()),
        ty: ast::TypeAnnotation {
            name: ast::synthetic_ident("any"),
            is_array: false,
            array_depth: 0,
            nullable: false,
        },
        span: expr.span(),
    }
}

impl Checker<'_> {
    /// Whether `expr` calls, on a built-in constructor, a method it inherits
    /// (`Object.hasOwnProperty("keys")`) instead of a static of its own.
    fn calls_inherited_static(&self, object: &ast::Expr, expr: &ast::Expr) -> bool {
        let (ast::Expr::Ident(name), ast::Expr::MethodCall { method, .. }) = (object, expr) else {
            return false;
        };
        self.text(name).starts_with(|c: char| c.is_ascii_uppercase())
            && matches!(
                self.text(method),
                "hasOwnProperty"
                    | "isPrototypeOf"
                    | "propertyIsEnumerable"
                    | "toString"
                    | "toLocaleString"
                    | "valueOf"
            )
    }

    /// Whether `expr` calls or writes an accessor of the class of `receiver`.
    fn uses_accessor(&self, receiver: Ty, expr: &ast::Expr) -> bool {
        let Ty::Instance(class) = receiver else {
            return false;
        };
        let name = match expr {
            ast::Expr::MethodCall { method, .. } => method,
            ast::Expr::FieldAssign { field, .. } | ast::Expr::Field { field, .. } => field,
            _ => return false,
        };
        let name = self.text(name);
        name == "__proto__"
            || self.method_of(class, &format!("get_{name}")).is_some()
            || self.method_of(class, &format!("set_{name}")).is_some()
            || self.is_replaced_method(class, name)
    }

    /// Lower a member expression with its receiver `object` as `any`.
    fn check_member_dynamically(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
        object: &ast::Expr,
    ) -> hir::Expr {
        let mut dynamic = expr.clone();
        if let ast::Expr::MethodCall { receiver: target, .. }
        | ast::Expr::Field { object: target, .. }
        | ast::Expr::FieldAssign { object: target, .. } = &mut dynamic
        {
            **target = as_any(object);
        }
        match &dynamic {
            ast::Expr::MethodCall { .. } => self.check_method_call(cx, &dynamic),
            ast::Expr::Field { .. } => self.check_field(cx, &dynamic),
            _ => self.check_field_assign(cx, &dynamic),
        }
    }

    /// A member call, read or write. The typed lowering knows the members and
    /// arities of each built-in type; a JavaScript value also takes expando
    /// properties (`array.helper = fn`) and looser calls (`xs.fill()`). When it
    /// rejects one on a built-in receiver, the same expression is lowered with
    /// the receiver as `any`. A class instance keeps its diagnostics, its members
    /// being declared by the program, except for what JavaScript lets any
    /// program do with an accessor: call the function a getter answers, or
    /// assign to one without a setter (a TypeError at run time).
    pub(in crate::check) fn typed_or_dynamic(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
        object: &ast::Expr,
    ) -> hir::Expr {
        if !self.replaced_methods.is_empty() {
            let name = match expr {
                ast::Expr::MethodCall { method, .. } => method,
                ast::Expr::FieldAssign { field, .. } | ast::Expr::Field { field, .. } => field,
                _ => unreachable!("a member expression"),
            };
            let is_super = matches!(object, ast::Expr::Ident(name) if self.text(name) == "super");
            if !is_super && self.replaced_methods.contains(self.text(name)) {
                let before = self.diagnostics.len();
                let receiver = self.check_expr(cx, object).ty;
                self.diagnostics.truncate(before);
                let name = self.text(name).to_string();
                if matches!(receiver, Ty::Instance(class) if self.is_replaced_method(class, &name))
                {
                    return self.check_member_dynamically(cx, expr, object);
                }
            }
        }
        let before = self.diagnostics.len();
        let typed = match expr {
            ast::Expr::MethodCall { .. } => self.check_method_call(cx, expr),
            ast::Expr::Field { .. } => self.check_field(cx, expr),
            _ => self.check_field_assign(cx, expr),
        };
        if self.diagnostics.len() == before {
            return typed;
        }
        if self.failed_inside(before, object.span()) {
            return typed;
        }
        let rejected = self.diagnostics.split_off(before);
        let receiver = self.check_expr(cx, object).ty;
        let built_in = matches!(
            receiver,
            Ty::Array | Ty::String | Ty::F64 | Ty::Boolean | Ty::Map | Ty::Set | Ty::RegExp
                | Ty::Promise | Ty::Function(_)
        ) || self.uses_accessor(receiver, expr)
            || self.calls_inherited_static(object, expr);
        if self.diagnostics.len() == before && built_in {
            let call = self.check_member_dynamically(cx, expr, object);
            if self.diagnostics.len() == before {
                return call;
            }
        }
        self.diagnostics.truncate(before);
        self.diagnostics.extend(rejected);
        typed
    }

    /// Whether one of the diagnostics from `first` on is about something
    /// strictly inside `span`: then the part is wrong, and lowering the whole
    /// another way would only report it again (and take twice as long at each
    /// level of nesting).
    fn failed_inside(&self, first: usize, span: Span) -> bool {
        self.diagnostics[first..].iter().any(|diagnostic| {
            diagnostic.span.is_some_and(|at| {
                at != span && at.start >= span.start && at.end <= span.end
            })
        })
    }

    /// A binary operation. The typed lowering wants operands of one kind; a
    /// pair it has no form for (`n < [7]`, a Map plus a string) is a JavaScript operation on two values all the same, and
    /// is lowered with both as `any`.
    pub(in crate::check) fn typed_or_dynamic_binary(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let before = self.diagnostics.len();
        let typed = self.check_binary_expr(cx, expr);
        let ast::Expr::Binary { lhs, rhs, op, span } = expr else {
            unreachable!()
        };
        if self.diagnostics.len() == before || self.failed_inside(before, *span) {
            return typed;
        }
        let rejected = self.diagnostics.split_off(before);
        // Two sized numbers of different kinds only meet where the program
        // declared them so, and then need an explicit conversion (PLAN.md 2.1).
        let numeric = |ty| matches!(ty, Ty::Int(_) | Ty::Float(_));
        if numeric(self.check_expr(cx, lhs).ty) && numeric(self.check_expr(cx, rhs).ty) {
            self.diagnostics.truncate(before);
            self.diagnostics.extend(rejected);
            return typed;
        }
        let dynamic = ast::Expr::Binary {
            lhs: Box::new(as_any(lhs)),
            rhs: Box::new(as_any(rhs)),
            op: *op,
            span: *span,
        };
        let value = self.check_binary_expr(cx, &dynamic);
        if self.diagnostics.len() == before {
            return value;
        }
        self.diagnostics.truncate(before);
        self.diagnostics.extend(rejected);
        typed
    }

    /// A call or construction with a spread argument. The typed lowering is
    /// tried first. Many builtin shapes have none for an argument count known
    /// only at run time (`Math.max(...xs, y)`, `f.call(o, ...xs)`,
    /// `String.fromCharCode(...codes)`): its diagnostics are then dropped and
    /// the callee is invoked as a value with the flattened list.
    pub(in crate::check) fn check_spread_shape(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let before = self.diagnostics.len();
        // The methods of a buffer and its views have fixed typed forms, none of
        // which takes a spread: the call is made by value.
        if let ast::Expr::MethodCall { receiver, .. } = expr {
            let ty = self.check_expr(cx, receiver).ty;
            self.diagnostics.truncate(before);
            if matches!(ty, Ty::Buffer | Ty::BufferView(_)) {
                if let Some(call) = self.spread_by_value(cx, expr) {
                    return call;
                }
            }
        }
        let typed = match expr {
            ast::Expr::Call { .. } => self.check_call(cx, expr),
            ast::Expr::MethodCall { .. } => self.check_method_call(cx, expr),
            _ => self.check_new(cx, expr),
        };
        if self.diagnostics.len() == before {
            return typed;
        }
        let rejected = self.diagnostics.split_off(before);
        match self.spread_by_value(cx, expr) {
            Some(call) if self.diagnostics.len() == before => call,
            _ => {
                self.diagnostics.truncate(before);
                self.diagnostics.extend(rejected);
                typed
            }
        }
    }

    /// The dynamic form of a spread call: `(callee, [...args])`.
    fn spread_by_value(&mut self, cx: &mut FunctionCx, expr: &ast::Expr) -> Option<hir::Expr> {
        let span = expr.span();
        let (args, module, native) = match expr {
            ast::Expr::Call { args, .. } => (args, "collections", "functionCallSpread"),
            ast::Expr::MethodCall { args, .. } => (args, "array", "methodCallSpread"),
            ast::Expr::New { args, .. } => (args, "collections", "proxyConstruct"),
            _ => return None,
        };
        let mut operands = match expr {
            ast::Expr::Call { callee: name, .. } | ast::Expr::New { class: name, .. } => {
                vec![self.check_expr(cx, &ast::Expr::Ident(*name))]
            }
            ast::Expr::MethodCall {
                receiver, method, ..
            } => {
                let method_name = self.text(method).to_string();
                if method_name.starts_with('#') {
                    return None;
                }
                let receiver = self.check_expr(cx, receiver);
                vec![receiver, Self::string_literal(method_name, span)]
            }
            _ => return None,
        };
        let elements = args
            .iter()
            .map(|arg| match arg {
                ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                other => ast::ArrayElement::Expr(other.clone()),
            })
            .collect();
        let mut list = self.check_expr(cx, &ast::Expr::ArrayLiteral { elements, span });
        self.box_function_array_elements(&mut list);
        for operand in &mut operands {
            if operand.ty != Ty::Any {
                let value = std::mem::replace(operand, self.poison(span));
                *operand = Self::box_to_any(value);
            }
        }
        operands.push(list);
        let (id, _) = zun_natives::resolve(module, native)?;
        Some(hir::Expr {
            kind: hir::ExprKind::CallBuiltin { id, args: operands },
            ty: Ty::Any,
            span,
        })
    }

    /// `f(a, ...xs, b)` on a function value: collect the arguments into one
    /// array literal (spreads flattened) and invoke through `functionCallSpread`.
    pub(in crate::check) fn check_spread_call(
        &mut self,
        cx: &mut FunctionCx,
        callee: &ast::Expr,
        args: &[ast::Expr],
        span: Span,
    ) -> Option<hir::Expr> {
        let callee_hir = self.check_expr(cx, callee);
        if !matches!(callee_hir.ty, Ty::Function(_) | Ty::Any) {
            return None;
        }
        // A receiver-taking callee gets its `undefined` receiver at run time, in
        // `functionCallSpread`, whether its type is known here or not.
        let elements = args
            .iter()
            .map(|arg| match arg {
                ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                other => ast::ArrayElement::Expr(other.clone()),
            })
            .collect();
        let literal = ast::Expr::ArrayLiteral { elements, span };
        let mut array = self.check_expr(cx, &literal);
        self.box_function_array_elements(&mut array);
        let (id, _) = zun_natives::resolve("collections", "functionCallSpread")?;
        Some(hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![callee_hir, array],
            },
            ty: Ty::Any,
            span,
        })
    }

    /// `{ slot = bound; test == null ? undefined : call }`: the shared shape of
    /// optional calls on dynamic receivers (`bound` evaluated exactly once).
    pub(in crate::check) fn optional_guarded(
        &mut self,
        cx: &mut FunctionCx,
        slot: hir::LocalSlot,
        bound: hir::Expr,
        test: ast::Expr,
        call: ast::Expr,
        span: Span,
    ) -> hir::Expr {
        self.optional_guarded_with(cx, slot, bound, test, call, None, span)
    }

    /// Like [`Self::optional_guarded`], with an explicit expression for the
    /// nullish case (default: `undefined`).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::check) fn optional_guarded_with(
        &mut self,
        cx: &mut FunctionCx,
        slot: hir::LocalSlot,
        bound: hir::Expr,
        test: ast::Expr,
        call: ast::Expr,
        nullish: Option<ast::Expr>,
        span: Span,
    ) -> hir::Expr {
        if let Some(probe) = nullish {
            // Nullish member: only a managed receiver (Map, class instance, Date ...)
            // may still resolve the method through the `?`-prefixed dynamic call;
            // anything else short-circuits to `undefined` without evaluating the
            // arguments.
            let Some((probe_id, _)) = zun_natives::resolve("collections", "optionalProbeOk") else {
                return self.poison(span);
            };
            let tmp_name = match &test {
                ast::Expr::Assign { value, .. } => match value.as_ref() {
                    ast::Expr::Field { object, .. } => object.as_ref().clone(),
                    _ => return self.poison(span),
                },
                _ => return self.poison(span),
            };
            let receiver_hir = self.check_expr(cx, &tmp_name);
            let ok = hir::Expr {
                kind: hir::ExprKind::CallBuiltin {
                    id: probe_id,
                    args: vec![Self::box_to_any(receiver_hir)],
                },
                ty: Ty::Boolean,
                span,
            };
            let probe_hir = self.check_expr(cx, &probe);
            let undefined_hir = self.check_expr(
                cx,
                &ast::Expr::Unary {
                    op: ast::UnaryOp::Void,
                    operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                    span,
                },
            );
            let nullish_hir = hir::Expr {
                kind: hir::ExprKind::Conditional {
                    condition: Box::new(ok),
                    when_true: Box::new(Self::box_to_any(probe_hir)),
                    when_false: Box::new(Self::box_to_any(undefined_hir)),
                },
                ty: Ty::Any,
                span,
            };
            let cond_ast = ast::Expr::Binary {
                op: ast::BinaryOp::LooseEq,
                lhs: Box::new(test),
                rhs: Box::new(ast::Expr::Null { span }),
                span,
            };
            let condition = self.check_condition(cx, &cond_ast);
            let call_hir = self.check_expr(cx, &call);
            let value = hir::Expr {
                kind: hir::ExprKind::Conditional {
                    condition: Box::new(condition),
                    when_true: Box::new(nullish_hir),
                    when_false: Box::new(Self::box_to_any(call_hir)),
                },
                ty: Ty::Any,
                span,
            };
            return hir::Expr {
                kind: hir::ExprKind::Sequence {
                    effect: Box::new(hir::Expr {
                        kind: hir::ExprKind::Assign {
                            slot,
                            value: Box::new(bound),
                        },
                        ty: Ty::Any,
                        span,
                    }),
                    value: Box::new(value),
                },
                ty: Ty::Any,
                span,
            };
        }
        let cond = ast::Expr::Conditional {
            condition: Box::new(ast::Expr::Binary {
                op: ast::BinaryOp::LooseEq,
                lhs: Box::new(test),
                rhs: Box::new(ast::Expr::Null { span }),
                span,
            }),
            when_true: Box::new(ast::Expr::Unary {
                op: ast::UnaryOp::Void,
                operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                span,
            }),
            when_false: Box::new(call),
            span,
        };
        let value = self.check_expr(cx, &cond);
        let ty = value.ty;
        hir::Expr {
            kind: hir::ExprKind::Sequence {
                effect: Box::new(hir::Expr {
                    kind: hir::ExprKind::Assign {
                        slot,
                        value: Box::new(bound),
                    },
                    ty: Ty::Any,
                    span,
                }),
                value: Box::new(value),
            },
            ty,
            span,
        }
    }
}
