use crate::check::*;

impl Checker<'_> {
    pub(in crate::check) fn check_new_target(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::Ident(_) = expr else {
            unreachable!()
        };
        // Inside a constructor `new.target` is the class that was
        // instantiated: the runtime class of `this` (the most-derived
        // class when reached through a `super(...)` chain). Everywhere
        // else it is `undefined`.
        if cx.is_constructor {
            // `this` is a local in the constructor itself and a *capture* in an
            // arrow written inside it. `cx.lookup` only answers for locals, so
            // reading it through the capture is what lets the arrow inherit
            // `new.target` the way the language says it does.
            let this_expr = match cx.lookup("this") {
                Some(slot) => Some(hir::Expr {
                    ty: cx.locals[slot as usize],
                    kind: hir::ExprKind::Local(slot),
                    span,
                }),
                None => cx.captures.get("this").map(|capture| hir::Expr {
                    kind: hir::ExprKind::CaptureLoad {
                        environment_slot: capture.environment_slot,
                        ty: capture.ty,
                        mode: capture.mode,
                    },
                    ty: capture.ty,
                    span,
                }),
            };
            if let Some(this_expr) = this_expr {
                let boxed = hir::Expr {
                    kind: hir::ExprKind::BoxAny {
                        value: Box::new(this_expr),
                    },
                    ty: Ty::Any,
                    span,
                };
                // One native read of the receiver's header rid, not
                // `this.constructor.__classDesc`. Those were two `DynamicGet`s
                // through the prototype chain, so a script that reassigned
                // `C.prototype.constructor` rewrote `new.target`. Measured
                // against node v25.9.0: `(A.prototype as any).constructor = B`
                // made `new A().seen === A` answer `false` (node: `true`), and
                // `(C.prototype as any).constructor = { __classDesc: 5 }` made
                // `typeof new C().t` answer `"number"` (node: `"function"`) --
                // a type `new.target` cannot have in JavaScript. The header rid
                // is the same fact, stored where no program can write it.
                let (id, _) = zun_natives::resolve("newTarget", "newTargetClass")
                    .expect("newTargetClass intrinsic must exist");
                return hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id,
                        args: vec![boxed],
                    },
                    ty: Ty::Any,
                    span,
                };
            }
        }
        let void_zero = ast::Expr::Unary {
            op: ast::UnaryOp::Void,
            operand: Box::new(ast::Expr::Number { value: 0.0, span }),
            span,
        };
        self.check_expr(cx, &void_zero)
    }

    pub(in crate::check) fn check_ident(
        &mut self,
        cx: &mut FunctionCx,
        expr: &ast::Expr,
    ) -> hir::Expr {
        let read = self.check_ident_strict(cx, expr);
        let ast::Expr::Ident(name) = expr else {
            unreachable!()
        };
        // §10.2.2: `this` read ahead of `super()` throws a ReferenceError.
        // The read stays as the (never reached) value, so it keeps its type.
        if cx.this_dead_zone == Some(self.super_calls) && self.text(name) == "this" {
            if let Some(throw) = self.this_before_super_error(expr.span()) {
                return hir::Expr {
                    ty: read.ty,
                    span: read.span,
                    kind: hir::ExprKind::Sequence {
                        effect: Box::new(throw),
                        value: Box::new(read),
                    },
                };
            }
        }
        // A function of sloppy code called with no receiver has the global
        // object for `this`.
        if !self.sloppy_source || cx.this_class.is_some() || self.text(name) != "this" {
            return read;
        }
        let span = expr.span();
        hir::Expr {
            kind: hir::ExprKind::Binary {
                op: ast::BinaryOp::Nullish,
                lhs: Box::new(Self::box_to_any(read)),
                rhs: Box::new(Self::box_to_any(hir::Expr {
                    kind: hir::ExprKind::RealmGlobal,
                    ty: Ty::DynamicObject,
                    span,
                })),
            },
            ty: Ty::Any,
            span,
        }
    }

    fn check_ident_strict(&mut self, cx: &mut FunctionCx, expr: &ast::Expr) -> hir::Expr {
        let span = expr.span();
        let ast::Expr::Ident(name) = expr else {
            unreachable!()
        };
        let text = self.text(name).to_string();
        // A `let`/`const` read before its declaration in an enclosing block of
        // this function: the temporal dead zone, a ReferenceError when the
        // read is evaluated.
        // A class binding has a dead zone too (§15.7.14 evaluates the class
        // with its binding uninitialised), but the exclusion below used to
        // cover every class, because `const C = class {}` is lowered to a
        // hoisted class whose own initializer names `C` -- a self-reference at
        // the class's own position, which would wrongly throw.
        //
        // So the exclusion is now that case only: a read *inside* the class's
        // own span.
        //
        // INERT TODAY, and kept because it is the half that will be needed. A
        // block-local class is hoisted out of its block's statement list, so it
        // never enters `in_dead_zone` and this test never fires -- which is why
        // `runtime-error-sites` still diverges on `class-tdz`. Closing that
        // needs the class to join `declare_forward_captures`, i.e. a cell with
        // the uninitialised mark that the reading closure tests at run time.
        // A *static* throw here would be wrong: a closure written above the
        // class and called after it is initialised must not throw, and only the
        // run-time mark can tell the two apart.
        let inside_own_class = self
            .classes_by_name
            .get(&text)
            .map(|&index| &self.classes[index as usize])
            .is_some_and(|class| {
                !class.local
                    || class.is_expression
                    || (span.start >= class.span_start && span.start < class.span_end)
            });
        if cx.in_dead_zone(&text) && !inside_own_class {
            if let Some(dead) = self.dead_zone_access(&text, Ty::Any, span) {
                return dead;
            }
        }
        if cx.tdz_names.contains(&text) {
            // Reading a parameter before its initialisation is a ReferenceError.
            if let Some((id, _)) = zun_natives::resolve("collections", "globalRead") {
                return hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id,
                        args: vec![Self::string_literal(format!("{text}"), span)],
                    },
                    ty: Ty::Any,
                    span,
                };
            }
        }
        match cx.lookup(&text) {
            Some(slot) if self.reads_through_global(cx, &text, slot) => {
                let read = self.global_get_expr(&text, span);
                Self::unbox_to(read, cx.locals[slot as usize])
            }
            Some(slot) => hir::Expr {
                ty: cx.locals[slot as usize],
                kind: if cx.boxed.contains(&slot) {
                    hir::ExprKind::CellLoad { slot }
                } else {
                    hir::ExprKind::Local(slot)
                },
                span,
            },
            None => {
                if text == "globalThis" || text == "global" {
                    return hir::Expr {
                        kind: hir::ExprKind::RealmGlobal,
                        ty: Ty::DynamicObject,
                        span,
                    };
                }
                // `this` outside a method (module scope, plain function):
                // strict-mode `undefined`.
                if text == "this" && !cx.captures.contains_key("this") {
                    if let Some(class_idx) = self.static_init_class {
                        let token = zun_natives::USER_CLASS_FLAG | (class_idx + 1);
                        return self.realm_descriptor_expr(token, span);
                    }
                    let void_zero = ast::Expr::Unary {
                        op: ast::UnaryOp::Void,
                        operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                        span,
                    };
                    return self.check_expr(cx, &void_zero);
                }
                if let Some(capture) = cx.captures.get(&text) {
                    let read = hir::Expr {
                        kind: hir::ExprKind::CaptureLoad {
                            environment_slot: capture.environment_slot,
                            ty: capture.ty,
                            mode: capture.mode,
                        },
                        ty: capture.ty,
                        span,
                    };
                    return self.forward_capture_read(cx, &text, read);
                }
                // `eval` read as a value is the indirect-eval function: the
                // module generates code from strings at run time.
                if text == "eval" && self.by_name.contains_key("eval") {
                    self.codegen_sites.push((span.start, span.end));
                }
                if let Some(&func) = self.by_name.get(&text) {
                    return hir::Expr {
                        kind: hir::ExprKind::FunctionRef { func },
                        ty: Ty::Function(func),
                        span,
                    };
                }
                if name.span.start < self.prelude_start && self.is_replaced_global(&text) {
                    if let Some((id, _)) = zun_natives::resolve("collections", "globalRead") {
                        return hir::Expr {
                            kind: hir::ExprKind::CallBuiltin {
                                id,
                                args: vec![Self::string_literal(text, span)],
                            },
                            ty: Ty::Any,
                            span,
                        };
                    }
                }
                // A variable of the module hides the built-in of its name:
                // `const console = new Recorder()`, read in a function. (The name
                // of a class of the program is the class: `const C = class {}`
                // itself reads it, to fill the variable.)
                let own_class = self.classes_by_name.get(&text).is_some_and(|&class| {
                    self.classes[class as usize].span_start < self.prelude_start
                });
                if !own_class
                    && self.module_globals.contains(&text)
                    && self.is_bound_over_class(cx, name, &text)
                {
                    return self.global_get_expr(&text, span);
                }
                // `String` / `Number` / `Boolean` as first-class values
                // (callbacks such as `xs.map(String)`).
                let coerce_name = match text.as_str() {
                    "String" => Some("__coerceString"),
                    "Number" => Some("__coerceNumber"),
                    "Boolean" => Some("__coerceBoolean"),
                    // The timer surface is lowered at the call site, so the
                    // bare name read as a value had nothing to resolve to.
                    _ => crate::check::module_init::timer_value_helper(text.as_str()),
                };
                if let Some(&func) = coerce_name.and_then(|n| self.by_name.get(n)) {
                    return hir::Expr {
                        kind: hir::ExprKind::FunctionRef { func },
                        ty: Ty::Function(func),
                        span,
                    };
                }
                // A declarative realm global read as a value yields its
                // opaque class descriptor (PLAN §3.1).
                if let Some(token) = self.realm_globals.get(&text).map(|b| b.token) {
                    return self.realm_descriptor_expr(token, span);
                }
                // A user class read as a value yields a class descriptor
                // (`USER_CLASS_FLAG | TypeDef rid`) usable by
                // `Reflect.construct` and `new Proxy(C, handler)`.
                if let Some(&class_idx) = self.classes_by_name.get(&text) {
                    let token = zun_natives::USER_CLASS_FLAG | (class_idx + 1);
                    return self.realm_descriptor_expr(token, span);
                }
                // A module global (top-level `let`/`const`) read from any
                // scope resolves through `globalGet` (dynamic).
                if self.module_globals.contains(&text) {
                    return self.global_get_expr(&text, span);
                }
                // An undeclared identifier is a run-time ReferenceError (it
                // may sit in dead code), not a compile error.
                if let Some((id, _)) = zun_natives::resolve("collections", "globalRead") {
                    return hir::Expr {
                        kind: hir::ExprKind::CallBuiltin {
                            id,
                            args: vec![Self::string_literal(text.clone(), span)],
                        },
                        ty: Ty::Any,
                        span,
                    };
                }
                self.error(span, format!("unknown variable `{text}`"));
                self.poison(span)
            }
        }
    }
}
