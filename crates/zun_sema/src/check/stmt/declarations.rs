use crate::check::*;

impl Checker<'_> {
    /// Whether every write to the local `name` provably stores a number (or the
    /// `undefined` of an out-of-range typed-array read), so a typed-array element
    /// local may be treated as numeric at every use. A never-reassigned local
    /// qualifies trivially. A reassigned one qualifies when each assignment is a
    /// literal, the variable itself, `array[...]` of a numeric typed-array view
    /// resolved at the declaration, or arithmetic over such a source (see
    /// `capture_analysis::numeric_source`). One other assignment, a capture by a
    /// closure, or a redeclaration of the name keeps the local `any`: narrowing a
    /// use before seeing a later `m = "7"` would turn `m + 1` into 8.
    fn reassigned_numeric_only(&self, cx: &FunctionCx, name: &str) -> bool {
        use capture_analysis::{ASSIGNED_FROM_READ, DECLARED, REDECLARED, UNSAFE_ASSIGNMENT};
        let names = &cx.mutated_names;
        if !names.contains(name) {
            return true;
        }
        if names.contains(&format!("{UNSAFE_ASSIGNMENT}{name}"))
            || names.contains(&format!("\u{1}{name}"))
            || names.contains(&format!("{REDECLARED}{name}"))
        {
            return false;
        }
        let prefix = format!("{ASSIGNED_FROM_READ}{name}{ASSIGNED_FROM_READ}");
        names.iter().filter_map(|marker| marker.strip_prefix(&prefix)).all(|array| {
            let Some(slot) = cx.lookup(array) else {
                return false;
            };
            // A same-named declaration in the body could shadow it at the write.
            let shadowed = names.contains(&format!("{REDECLARED}{array}"))
                || (usize::from(slot) < cx.param_slot_count
                    && names.contains(&format!("{DECLARED}{array}")));
            let numeric_view = match cx.locals[slot as usize] {
                Ty::BufferView(kind) => {
                    crate::typed_arrays::method(kind, "getAny").is_some()
                        && !matches!(
                            crate::typed_arrays::method(kind, "get"),
                            Some((_, Ty::Int(k), _)) if k.bits > 32
                        )
                }
                _ => false,
            };
            numeric_view && !shadowed && !cx.boxed.contains(&slot)
        })
    }

    pub(in crate::check) fn check_destructure_stmt(
        &mut self,
        cx: &mut FunctionCx,
        stmt: &ast::Stmt,
    ) -> hir::Stmt {
        let ast::Stmt::Destructure { pattern, init, .. } = stmt else {
            unreachable!()
        };
        let value = self.check_expr(cx, init);
        let mut out = Vec::new();
        self.bind_pattern(cx, pattern, value, &mut out);
        hir::Stmt::Group(out)
    }

    pub(in crate::check) fn check_let_stmt(
        &mut self,
        cx: &mut FunctionCx,
        stmt: &ast::Stmt,
    ) -> hir::Stmt {
        let ast::Stmt::Let { name, ty, init, .. } = stmt else {
            unreachable!()
        };
        if matches!(init, ast::Expr::Function(_)) && !cx.mutated_names.contains(self.text(name)) {
            self.closure_self_name = Some(self.text(name).to_string());
        }
        if let Some(slot) = self.forward_slot(cx, name) {
            return self.check_forward_let(cx, slot, ty.as_ref(), init);
        }
        if self.initializer_references_name(cx, &self.text(name).to_string(), init) {
            return self.check_self_referencing_let(cx, name, ty.as_ref(), init);
        }
        // The adapter's injected `arguments = [p1, ..., ...rest]` (name and
        // literal share one span): trimmed to the real call-site count.
        let injected_arguments = self.text(name) == "arguments"
            && matches!(init, ast::Expr::ArrayLiteral { span: literal, .. } if *literal == name.span);
        let mut init = self.check_expr(cx, init);
        self.closure_self_name = None;
        if injected_arguments && init.ty == Ty::Array {
            if let Some((trim_id, _)) = zun_natives::resolve("collections", "argumentsObject") {
                let (span_of, ty) = (init.span, init.ty);
                init = hir::Expr {
                    kind: hir::ExprKind::CallBuiltin {
                        id: trim_id,
                        args: vec![init],
                    },
                    ty,
                    span: span_of,
                };
            }
        }
        let declared = ty.as_ref().map(|t| self.resolve_annotation(t));
        // `let x: int = 1` — retype an integral number literal to the
        // declared numeric type.
        if let Some(d) = declared {
            coerce_numeric_literal(&mut init, d);
        }
        let var_ty = match declared {
            Some(declared) => {
                if !declared.is_error()
                    && !init.ty.is_error()
                    && !self.is_assignable(init.ty, declared)
                {
                    self.error(
                        init.span,
                        format!(
                            "initializer type {:?} does not match declared type {declared:?}",
                            init.ty
                        ),
                    );
                }
                init = Self::unbox_to(init, declared);
                declared
            }
            // A function stores something else in this module binding: the
            // entry's copy would read it converted to the inferred type.
            None if self.widened_lets.contains(&name.span.start)
                || (cx.is_module_scope
                    && cx.scopes.len() == 2
                    && self.global_stores.get(self.text(name)).is_some_and(|stores| {
                        stores.iter().any(|&stored| !self.store_keeps_type(stored, init.ty))
                    })) =>
            {
                init = Self::box_to_any(init);
                Ty::Any
            }
            // An unannotated reassigned variable initialised from an integer-typed
            // value (`let hi = arr.length - 1`) is a JS `number`: widen to f64 so
            // later float assignments type-check.
            None if init.ty.is_int() && cx.mutated_names.contains(self.text(name)) => {
                let span = init.span;
                init = hir::Expr {
                    kind: hir::ExprKind::Convert {
                        value: Box::new(init),
                    },
                    ty: Ty::F64,
                    span,
                };
                Ty::F64
            }
            None => init.ty,
        };
        let name_text = self.text(name).to_string();
        // A function-valued variable that is reassigned somewhere holds
        // an arbitrary function: calls go through the dynamic path.
        let reassigned_fn = declared.is_none()
            && matches!(var_ty, Ty::Function(_))
            && cx.mutated_names.contains(&name_text)
            && cx.mutated_names.contains(&format!("{name_text}"));
        let boxed_fn = reassigned_fn
            && cx.mutated_names.contains(&name_text)
            && cx.mutated_names.contains(&format!("{name_text}"));
        if reassigned_fn {
            self.reassigned_fn_names.insert(name_text.clone());
        }
        let var_ty = if reassigned_fn {
            Ty::Function(hir::DYNAMIC_FUNCTION)
        } else {
            var_ty
        };
        let slot = cx.declare(&name_text, var_ty);
        if declared.is_none() {
            cx.inferred_lets.insert(slot, name.span.start);
            if cx.is_module_scope && cx.scopes.len() == 2 && var_ty != Ty::Any {
                self.inferred_globals
                    .insert(name_text.clone(), (name.span.start, var_ty));
            }
        }
        // A never-reassigned local bound to a typed-array element read is typed
        // like the read: a numeric consumer narrows it, and the post-pass in
        // `typed_element_locals` makes the slot an `f64` unless a use observes it.
        if declared.is_none()
            && !cx.is_module_scope
            && Self::any_element_read_kind(&init).is_some()
            && self.reassigned_numeric_only(cx, &name_text)
        {
            cx.typed_elements.insert(slot);
        }
        if var_ty == Ty::Array
            && match ty.as_ref() {
                Some(a) => self.is_number_array_annotation(a),
                None => {
                    // An inferred element type is only sound while nothing can
                    // put a non-number into the array: the name must never
                    // escape or be mutated through (`push`, `xs[i] = ..`,
                    // passing it on, capturing it), and a module-level local
                    // is reachable from every function, so never infers.
                    !cx.is_module_scope
                        && !cx.mutated_names.contains(&format!("\u{2}{name_text}"))
                        && is_numeric_array_literal(&init)
                }
            }
            && !cx.mutated_names.contains(&name_text)
        {
            cx.number_arrays.insert(slot);
        }
        // A variable that a closure may capture and that is assigned
        // somewhere is boxed from its declaration, so every access
        // lowered before the capturing closure already uses the cell.
        if cx.mutated_names.contains(&name_text)
            && cx.mutated_names.contains(&format!("\u{1}{name_text}"))
            && (boxed_fn || !matches!(var_ty, Ty::Function(_)))
        {
            cx.boxed.insert(slot);
        }
        if cx.boxed.contains(&slot) {
            hir::Stmt::BoxedLet { slot, init }
        } else {
            hir::Stmt::Let { slot, init }
        }
    }

    /// `const r = f(() => r)`: declare `r` as a cell-backed local before checking
    /// the initializer, so closures created inside it capture the cell and
    /// observe the value once the initializer completes.
    ///
    /// A reference-typed annotation (class instance, array, map, ...) is kept: the
    /// cell starts as `null` of that type. Value-typed annotations (number,
    /// string, boolean, bigint, ...) have no null placeholder, so the variable is
    /// dynamic (`any`) instead.
    fn check_self_referencing_let(
        &mut self,
        cx: &mut FunctionCx,
        name: &ast::Name,
        annotation: Option<&ast::TypeAnnotation>,
        init: &ast::Expr,
    ) -> hir::Stmt {
        let span = init.span();
        let name_text = self.text(name).to_string();
        let declared = annotation.map(|t| self.resolve_annotation(t));
        let var_ty = match declared {
            Some(
                ty @ (Ty::Array
                | Ty::Map
                | Ty::Set
                | Ty::WeakMap
                | Ty::WeakSet
                | Ty::WeakRef
                | Ty::RegExp
                | Ty::Promise
                | Ty::DynamicObject
                | Ty::Instance(_)),
            ) => ty,
            _ => Ty::Any,
        };
        // `var a = a` where `a` is also a parameter: per spec the body's var
        // scope is seeded from the parameter scope, so the initializer reads
        // the **parameter**, not the binding being declared -- which is still
        // the `undefined` placeholder below. Resolving it before `declare`
        // shadows the outer name is what makes `body=start` instead of
        // `body=undefined`, and only when an outer binding exists: with none,
        // the old order stands so `var x = x` still answers `undefined`
        // through its own hoisted cell.
        let seeded = if cx.lookup(&name_text).is_some() {
            Some(self.check_expr(cx, init))
        } else {
            None
        };
        let slot = cx.declare(&name_text, var_ty);
        cx.boxed.insert(slot);
        cx.mutated.insert(slot);
        let placeholder = if var_ty == Ty::Any {
            let undefined = self.check_expr(
                cx,
                &ast::Expr::Unary {
                    op: ast::UnaryOp::Void,
                    operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                    span,
                },
            );
            Self::box_to_any(undefined)
        } else {
            hir::Expr {
                kind: hir::ExprKind::Null,
                ty: var_ty,
                span,
            }
        };
        let mut value = match seeded {
            Some(value) => value,
            None => self.check_expr(cx, init),
        };
        if var_ty == Ty::Any {
            value = Self::box_to_any(value);
        } else if !value.ty.is_error() && !self.is_assignable(value.ty, var_ty) {
            self.error(
                value.span,
                format!(
                    "initializer type {:?} does not match declared type {var_ty:?}",
                    value.ty
                ),
            );
        }
        hir::Stmt::Group(vec![
            hir::Stmt::BoxedLet {
                slot,
                init: placeholder,
            },
            hir::Stmt::Expr(hir::Expr {
                ty: var_ty,
                kind: hir::ExprKind::CellStore {
                    slot,
                    value: Box::new(value),
                },
                span,
            }),
        ])
    }
}

/// Whether an unannotated declaration's checked initializer is an array
/// literal whose every element is statically numeric (`f64`, `f32` or an
/// integer kind), so the local can be treated like a `: number[]` one
/// (`FunctionCx::number_arrays`). A hole, a spread (lowered to
/// `ArraySpreadLiteral`, so never matched here) and the empty literal give no
/// evidence of the element type and do not qualify. Element reads still
/// report `any` and are typed `number` by the operator, exactly as for an
/// annotated array (PLAN.md section 2.1).
fn is_numeric_array_literal(init: &hir::Expr) -> bool {
    let hir::ExprKind::ArrayLiteral { elements } = &init.kind else {
        return false;
    };
    !elements.is_empty()
        && elements.iter().all(|e| {
            e.as_ref()
                .is_some_and(|e| matches!(e.ty, Ty::Float(_) | Ty::Int(_)))
        })
}
