use crate::check::*;

impl Checker<'_> {
    /// The arguments of a construction decided at run time, as one array:
    /// `new C(a, ...xs)` passes `[a, ...xs]`.
    pub(in crate::check) fn arguments_array(
        &mut self,
        cx: &mut FunctionCx,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        if super::has_spread(args) {
            let elements = args
                .iter()
                .map(|arg| match arg {
                    ast::Expr::Spread { expr, .. } => ast::ArrayElement::Spread((**expr).clone()),
                    other => ast::ArrayElement::Expr(other.clone()),
                })
                .collect();
            return self.check_expr(cx, &ast::Expr::ArrayLiteral { elements, span });
        }
        let elements = args.iter().map(|arg| Some(self.check_expr(cx, arg))).collect();
        hir::Expr {
            kind: hir::ExprKind::ArrayLiteral { elements },
            ty: Ty::Array,
            span,
        }
    }

    pub(in crate::check) fn check_new_dynamic(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::NewDynamic { callee, args, .. } = expr else {
            unreachable!()
        };
        // `new (expr)(...args)`: any expression of proxy type is
        // evaluated to a value, then routed through `proxyConstruct`.
        // Design boundary: only class targets are constructible
        // (Zun has typed classes, no `function.prototype` + `this`
        // construction model), and `newTarget` is approximated by the
        // target (subclass newTarget selection needs a prototype model).
        // `new ns.C(...args)` where `ns` is a dynamic (`any`) local holding a
        // module namespace from `import()`: construct the class export
        // cross-module at run time (the hand parser spelled this as a
        // dotted class name; OXC spells it as a member-expression callee).
        if let ast::Expr::Field { object, field, .. } = callee.as_ref() {
            if let ast::Expr::Ident(base) = object.as_ref() {
                let base_text = self.text(base).to_string();
                let base_is_dynamic = !self.classes_by_name.contains_key(&base_text)
                    && !self.realm_globals.contains_key(&base_text)
                    && (cx.lookup(&base_text).is_some_and(|slot| {
                        matches!(cx.locals[slot as usize], Ty::Any | Ty::DynamicObject)
                    }) || self.dynamic_module_global_name(cx, base, &base_text));
                if base_is_dynamic {
                    let member = self.text(field).to_string();
                    let base_expr = self.check_expr(cx, &ast::Expr::Ident(*base));
                    let member_expr = hir::Expr {
                        kind: hir::ExprKind::String(member),
                        ty: Ty::String,
                        span: field.span,
                    };
                    // The checker cannot tell a module namespace from any other
                    // dynamic value, so the ordinary member read travels along:
                    // the runtime constructs through it whenever the base is not
                    // a namespace exporting that class.
                    let member_value = self.check_expr(cx, callee);
                    let args_array = self.arguments_array(cx, args, span);
                    if let Some((id, _)) = zun_natives::resolve("collections", "dynamicConstruct") {
                        return hir::Expr {
                            kind: hir::ExprKind::CallBuiltin {
                                id,
                                args: vec![base_expr, member_expr, args_array, member_value],
                            },
                            ty: Ty::Any,
                            span,
                        };
                    }
                }
            }
        }
        let callee = self.check_expr(cx, callee);
        // A dynamic-object callee (`new this(...)` in a function whose
        // receiver is dynamic, such as a static method of a run-time class)
        // is decided at run time like any other dynamic value.
        let callee = if callee.ty == Ty::DynamicObject {
            hir::Expr {
                span: callee.span,
                kind: hir::ExprKind::BoxAny {
                    value: Box::new(callee),
                },
                ty: Ty::Any,
            }
        } else {
            callee
        };
        // A function value too, not only `Ty::Any`. Sema used to lower a
        // `Ty::Function(_)` callee as "not a constructor", evaluating the
        // arguments and throwing -- which is why `new ((C as any).bind(null,
        // 9))()` emitted `const.undef` and died while the same bind through a
        // variable worked. A bound function **is** constructible, and the
        // runtime already decides correctly, so the choice belongs there and
        // not in a compile-time assumption.
        if matches!(callee.ty, Ty::Any | Ty::Function(_)) {
            // A dynamic callee may hold a proxy over a class: construct through
            // it at run time (anything else throws a TypeError there).
            let args_array = self.arguments_array(cx, args, span);
            if let Some((id, _)) = zun_natives::resolve("collections", "proxyConstruct") {
                return hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id,
                        args: vec![callee, args_array],
                    },
                    ty: Ty::Any,
                    span,
                };
            }
        }
        if matches!(callee.ty, Ty::Any | Ty::Function(_)) {
            // A dynamic callee reaches `new` as a plain value: only classes
            // are constructible, so anything else throws a TypeError
            // ("... is not a constructor") once the arguments are evaluated.
            let mut result = self.runtime_type_error(cx, span);
            for arg in args.iter().rev() {
                let effect = self.check_expr(cx, arg);
                result = hir::Expr {
                    kind: hir::ExprKind::Sequence {
                        effect: Box::new(effect),
                        value: Box::new(result),
                    },
                    ty: Ty::Any,
                    span,
                };
            }
            return result;
        }
        if callee.ty != Ty::Proxy {
            self.error(span, "`new (expr)(...)` requires a Proxy-typed expression");
            return self.poison(span);
        }
        let args_array = self.arguments_array(cx, args, span);
        let Some((id, _)) = zun_natives::resolve("collections", "proxyConstruct") else {
            self.error(span, "missing `proxyConstruct` intrinsic");
            return self.poison(span);
        };
        hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![callee, args_array],
            },
            ty: Ty::Any,
            span,
        }
    }

    pub(in crate::check) fn check_new(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::New { class, args, .. } = expr else {
            unreachable!()
        };
        let name = self.text(class).to_string();
        if self.is_bound_over_class(cx, class, &name) {
            let dynamic = ast::Expr::NewDynamic {
                callee: Box::new(ast::Expr::Ident(*class)),
                args: args.clone(),
                span,
            };
            return self.check_expr(cx, &dynamic);
        }
        // A namespace object is not a constructor: `new Math()` and
        // `new JSON()` built an instance of the prelude class that models the
        // namespace, where node throws a TypeError. Neither `try_realm_ctor`
        // nor `try_new_builtin` claims these names (measured by tracing
        // `check_new`), so they fell through to the ordinary class path. The
        // prelude guard throws at run time, which is what the fixture catches.
        //
        // `Iterator` is here too, but for a different reason and with its own
        // message: it is an *abstract* base, constructible only through a
        // subclass's `super()`. Direct construction throws, and the two cases
        // differ only in `new.target` -- which the syntax already separates,
        // since a `super()` call never spells `new Iterator(...)`.
        let abstract_base = name == "Iterator";
        if (abstract_base
            || matches!(name.as_str(), "Math" | "JSON" | "Reflect" | "Atomics" | "crypto"))
            && cx.lookup(&name).is_none()
        {
            let helper = if abstract_base {
                "__zunAbstractClass"
            } else {
                "__zunNotConstructor"
            };
            if let Some(&func) = self.by_name.get(helper) {
                let mut result = hir::Expr {
                    kind: hir::ExprKind::Call {
                        func,
                        args: vec![hir::Expr {
                            kind: hir::ExprKind::String(name.clone()),
                            ty: Ty::String,
                            span,
                        }],
                    },
                    ty: Ty::Any,
                    span,
                };
                // The arguments are still evaluated, per spec order.
                for arg in args.iter().rev() {
                    let effect = self.check_expr(cx, arg);
                    result = hir::Expr {
                        kind: hir::ExprKind::Sequence {
                            effect: Box::new(effect),
                            value: Box::new(result),
                        },
                        ty: Ty::Any,
                        span,
                    };
                }
                return result;
            }
        }
        // The deprecated `new Buffer(arg, encodingOrOffset, length)`.
        if name == "Buffer" && !self.classes_by_name.contains_key("Buffer") {
            return self.check_buffer_ctor(cx, args, span);
        }
        // Forms that must be caught before the realm/built-in paths
        // (collection-argument sugar, `new Function`, cross-module and
        // proxy-local construction).
        if let Some(expr) = self.try_new_early(cx, class, &name, args, span) {
            return expr;
        }
        // Declarative realm globals (PLAN §3.1): a registered base type
        // lowers `new <Name>()` through its recorded constructor shape.
        // On a miss we fall through to the hardcoded paths unchanged.
        if let Some(expr) = self.try_realm_ctor(cx, &name, args, span) {
            return expr;
        }
        // The hardcoded built-in constructors (buffer views, `BigInt`,
        // `Proxy`, managed collections, `Array`, and the wrapper objects).
        if let Some(expr) = self.try_new_builtin(cx, &name, class, args, span) {
            return expr;
        }
        // The final user-class construction path.
        self.new_class_construct(cx, class, &name, args, span)
    }
}
