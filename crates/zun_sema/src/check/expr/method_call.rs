use crate::check::*;

impl Checker<'_> {
    pub(in crate::check) fn check_method_call(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::MethodCall {
            receiver,
            method,
            args,
            ..
        } = expr
        else {
            unreachable!()
        };
        // `receiver.#staticMethod(...)` through anything but the class's own
        // name: a static private lives only on its declaring class, so the
        // receiver is brand-checked at run time before the call.
        if self.text(method).starts_with('#') {
            let mut peeled = receiver.as_ref();
            while let ast::Expr::Cast { expr, .. } = peeled {
                peeled = expr;
            }
            let by_name = matches!(
                peeled,
                ast::Expr::Ident(name) if cx.lookup(self.text(name)).is_none()
                    && self.classes_by_name.contains_key(self.text(name))
            );
            if !by_name {
                if let Some((owner, true)) =
                    self.private_owner_at(cx.this_class, span.start, self.text(method))
                {
                    if let Some(expr) = self.branded_static_private(
                        cx,
                        owner,
                        receiver,
                        method,
                        PrivateUse::Call(args),
                        span,
                    ) {
                        return expr;
                    }
                }
            }
        }
        // AST-phase interceptors (the `.call`/`.apply` prototype forms,
        // identifier-receiver namespace statics, and the static-regex fast
        // path), in their original order (see `mcall_statics.rs`).
        if let Some(e) = self.try_mcall_spread_dynamic(cx, receiver.as_ref(), method, args, span) {
            return e;
        }
        if let Some(e) = self.try_mcall_object_hasown(cx, receiver.as_ref(), method, args, span) {
            return e;
        }
        if let Some(e) = self.try_mcall_array_proto_call(cx, receiver.as_ref(), method, args, span)
        {
            return e;
        }
        if let Some(e) =
            self.try_mcall_proto_apply_tostring(cx, receiver.as_ref(), method, args, span)
        {
            return e;
        }
        if let Some(e) =
            self.try_mcall_typed_static_call(cx, receiver.as_ref(), method, args, span)
        {
            return e;
        }
        if let Some(e) = self.try_mcall_math_apply(cx, receiver.as_ref(), method, args, span) {
            return e;
        }
        if let Some(e) = self.try_mcall_ident_receiver(cx, receiver.as_ref(), method, args, span) {
            return e;
        }
        if let Some(e) = self.try_mcall_static_regex(cx, receiver.as_ref(), method, args, span) {
            return e;
        }
        let receiver_ast = receiver.clone();
        let mut receiver = self.check_expr(cx, receiver);
        let mname = self.text(method).to_string();
        // `f.toString()` is the text of the function, as `String(f)` is.
        if matches!(receiver.ty, Ty::Function(_)) && mname == "toString" && args.is_empty() {
            return self.to_string_for_parse(receiver);
        }
        // A function-valued field (`bump = () => ...`) is invoked through its
        // value, not through a method slot. One typed `any` goes through the
        // dynamic member call below, which passes the object as `this`.
        let by_name = args.len() <= 6 && !super::spread_optional::has_spread(args);
        if let Ty::Instance(class) = receiver.ty {
            let dynamic_field = by_name
                && !mname.starts_with('#')
                && self.full_fields(class).iter().any(|(name, ty, is_static, _)| {
                    !is_static && *name == mname && *ty == Ty::Any
                });
            if self.method_of(class, &mname).is_none()
                && self.field_of(class, &mname).is_some()
                && !dynamic_field
            {
                let callee = ast::Expr::Field {
                    object: receiver_ast.clone(),
                    field: method.clone(),
                    span,
                };
                let call = ast::Expr::ComputedCall {
                    callee: Box::new(callee),
                    args: args.clone(),
                    span,
                };
                return self.check_expr(cx, &call);
            }
        }
        // An integer-typed receiver (`s.codePointAt(0)!`) is a JS number:
        // widen it so the `Number.prototype` methods apply.
        if receiver.ty.is_int()
            && matches!(
                mname.as_str(),
                "toString"
                    | "toFixed"
                    | "toExponential"
                    | "toPrecision"
                    | "toLocaleString"
                    | "valueOf"
            )
        {
            let receiver_span = receiver.span;
            receiver = hir::Expr {
                kind: hir::ExprKind::Convert {
                    value: Box::new(receiver),
                },
                ty: Ty::F64,
                span: receiver_span,
            };
        }
        // A typed-array / DataView / ArrayBuffer receiver takes the statically
        // typed lowering when its arguments fit; otherwise the checker's
        // diagnostics from that attempt are discarded and the call is resolved
        // by name at run time, as for an `any` receiver.
        if matches!(receiver.ty, Ty::BufferView(_) | Ty::Buffer) {
            let before = self.diagnostics.len();
            let backup = receiver.clone();
            let typed = self.check_method_call_tail(cx, receiver, mname.clone(), method, args, span);
            if self.diagnostics.len() == before {
                return typed;
            }
            self.diagnostics.truncate(before);
            return match self.mcall_view_dynamic_forced(cx, backup, &mname, method, args, span) {
                Ok(e) => e,
                Err(_) => self.poison(span),
            };
        }
        // A Symbol primitive has no class: its methods resolve by name through
        // the same dynamic dispatch an `any` receiver reaches, which lands on
        // the `Symbol.prototype` built-ins (`toString`, `valueOf`, ...).
        if receiver.ty == Ty::Symbol {
            return match self.mcall_view_dynamic_forced(cx, receiver, &mname, method, args, span) {
                Ok(e) => e,
                Err(receiver) => {
                    self.error(receiver.span, "too many arguments in a Symbol method call");
                    self.poison(span)
                }
            };
        }
        // `object.f()` where `f` is an `any` field or a getter: the function it
        // holds is called with the object as `this`, as by name at run time.
        if let Ty::Instance(class) = receiver.ty {
            let holds_function = !mname.starts_with('#')
                && self.method_of(class, &mname).is_none()
                && (self.method_of(class, &format!("get_{mname}")).is_some()
                    || self
                        .full_fields(class)
                        .iter()
                        .any(|(name, ty, is_static, _)| {
                            !is_static && *name == mname && *ty == Ty::Any
                        }));
            if holds_function {
                let backup = receiver.clone();
                if let Ok(call) =
                    self.mcall_view_dynamic_forced(cx, receiver, &mname, method, args, span)
                {
                    return call;
                }
                return self.check_method_call_tail(cx, backup, mname, method, args, span);
            }
        }
        self.check_method_call_tail(cx, receiver, mname, method, args, span)
    }

    fn check_method_call_tail(
        &mut self,
        cx: &mut FunctionCx,
        receiver: hir::Expr,
        mname: String,
        method: &ast::Name,
        args: &[ast::Expr],
        span: Span,
    ) -> hir::Expr {
        let receiver = match self.mcall_array_mutators(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_array_push_splice(cx, receiver, &mname, method, args, span)
        {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver =
            match self.mcall_array_splice_sorted(cx, receiver, &mname, method, args, span) {
                Ok(e) => return e,
                Err(r) => r,
            };
        let receiver = match self.mcall_array_with_spliced(cx, receiver, &mname, method, args, span)
        {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver =
            match self.mcall_array_concat_reduce(cx, receiver, &mname, method, args, span) {
                Ok(e) => return e,
                Err(r) => r,
            };
        let receiver = match self.mcall_promise_dynamic(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        // `String.prototype.concat(...strs)` — variadic. Folded into a
        // chain of the two-argument string `concat` native; zero
        let receiver = match self.mcall_string_concat(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_string_dynamic(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_string_slice_split(cx, receiver, &mname, method, args, span)
        {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_string_replace_all(cx, receiver, &mname, method, args, span)
        {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver =
            match self.mcall_string_replace_match(cx, receiver, &mname, method, args, span) {
                Ok(e) => return e,
                Err(r) => r,
            };
        let receiver = match self.mcall_view_dynamic(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_buffer_views(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_buffer_set(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        // synthesized when it is omitted. The ICU4X-backed
        // `stringNormalize` native validates the form at run time.
        let receiver = match self.mcall_string_normalize(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_managed(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_number_a(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_number_b(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_number_c(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        let receiver = match self.mcall_primitive_tail(cx, receiver, &mname, method, args, span) {
            Ok(e) => return e,
            Err(r) => r,
        };
        self.mcall_instance_dispatch(cx, receiver, mname, method, args, span)
    }
}
