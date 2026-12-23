use crate::check::*;

impl Checker<'_> {
    /// The signature of a [`hir::FuncIndex`], or `None` when the index does not
    /// denote a declared function with one.
    ///
    /// **This is the only sanctioned way to get a `Signature` from a
    /// `FuncIndex`.** `self.signatures` is parallel to `Program::functions`
    /// alone: it holds no entry for a closure (`Program::closures` is a
    /// separate vector, and `check_closure_expr` pushes a `ClosureFunction`,
    /// not a `Signature`) and none for the three dynamic sentinels. Indexing it
    /// with `self.signatures[func as usize]` after an `if let
    /// Ty::Function(func)` is therefore only correct while no closure index can
    /// reach that type — see the warning on [`hir::FuncIndex`], where the tag
    /// sits *below* the sentinels and so passes every `func < DYNAMIC_*` test.
    ///
    /// `None` must be treated as "take the dynamic path", never as "assume
    /// index 0": a wrong signature here is a wrong arity, a wrong `.name`, or a
    /// wrong call target, and nothing downstream would notice.
    pub(in crate::check) fn signature_of(&self, func: hir::FuncIndex) -> Option<&Signature> {
        let plain = hir::as_plain_function(func)?;
        self.signatures.get(plain as usize)
    }

    /// Whether `func` denotes a declared function whose signature is readable,
    /// i.e. the concrete case of an `if let Ty::Function(func)`. The positive
    /// test to use in place of `func < hir::DYNAMIC_REDUCER`.
    pub(in crate::check) fn has_plain_signature(&self, func: hir::FuncIndex) -> bool {
        self.signature_of(func).is_some()
    }

    /// Normalise a `FuncIndex` taken out of a `Ty::Function` at the point it is
    /// extracted: keep it if it is a dynamic sentinel or a plain function index
    /// with a readable signature, and otherwise erase it to
    /// [`hir::DYNAMIC_FUNCTION`].
    ///
    /// This is the one guard that makes the many `self.signatures[func as
    /// usize]` reads downstream of an `if let Ty::Function(func)` sound. The
    /// case it erases is a [`hir::CLOSURE_FUNC_BASE`]-tagged closure index: no
    /// closure signature table exists yet, so there is nothing to read, and the
    /// tag is numerically *below* the sentinels and would otherwise be taken
    /// for a `functions` index and silently read the wrong row.
    ///
    /// Erasing to the dynamic sentinel is the conservative answer — a dynamic
    /// indirect call is always correct, merely slower — and it keeps the
    /// `FuncIndex` that reaches `zun_ilgen` inside the one index space
    /// `lower_indirect_call` can tokenise.
    pub(in crate::check) fn callable_func_index(&self, func: hir::FuncIndex) -> hir::FuncIndex {
        if hir::is_dynamic_sentinel(func) || self.has_plain_signature(func) {
            func
        } else {
            hir::DYNAMIC_FUNCTION
        }
    }

    /// `(this as any).#x`: the cast only silences the type checker, so inside a
    /// class body a cast-wrapped `this` is the typed instance receiver again.
    pub(in crate::check) fn peel_this_cast(&self, cx: &FunctionCx, expr: &ast::Expr) -> ast::Expr {
        let mut inner = expr;
        while let ast::Expr::Cast { expr: next, .. } = inner {
            inner = next;
        }
        match inner {
            ast::Expr::Ident(name) if cx.this_class.is_some() && self.text(name) == "this" => {
                inner.clone()
            }
            _ => expr.clone(),
        }
    }

    /// A private name resolves lexically to the enclosing class, so a receiver
    /// the checker only knows as `any` (`other.#x` after a `v is Point` guard)
    /// is downcast to that class; a wrong-brand value then fails the cast with a
    /// TypeError at run time.
    pub(in crate::check) fn assume_private_receiver(
        &mut self,
        cx: &FunctionCx,
        object: hir::Expr,
        name: &str,
    ) -> hir::Expr {
        if !matches!(object.ty, Ty::Any | Ty::DynamicObject) {
            return object;
        }
        // The private name is lexical: the innermost enclosing class that
        // declares it, which for a nested class may be an outer one.
        let Some((class, false)) = self.private_owner_at(cx.this_class, object.span.start, name)
        else {
            return object;
        };
        let span = object.span;
        hir::Expr {
            kind: hir::ExprKind::Convert {
                value: Box::new(Self::box_to_any(object)),
            },
            ty: Ty::Instance(class),
            span,
        }
    }

    /// An expression that throws a `TypeError` when evaluated (calling
    /// `undefined`), used for writes the language rejects at run time.
    pub(in crate::check) fn runtime_type_error(
        &mut self,
        cx: &mut FunctionCx,
        span: Span,
    ) -> hir::Expr {
        let callee = self.check_expr(
            cx,
            &ast::Expr::Unary {
                op: ast::UnaryOp::Void,
                operand: Box::new(ast::Expr::Number { value: 0.0, span }),
                span,
            },
        );
        hir::Expr {
            kind: hir::ExprKind::IndirectCall {
                callee: Box::new(callee),
                args: Vec::new(),
                func: hir::DYNAMIC_FUNCTION,
            },
            ty: Ty::Any,
            span,
        }
    }

    /// An iterable spread source that is not statically an Array (a string, a Set,
    /// an `any` value) is materialized through the iteration protocol.
    pub(in crate::check) fn spread_source_to_array(&mut self, source: hir::Expr) -> hir::Expr {
        if source.ty == Ty::Array || source.ty.is_error() {
            return source;
        }
        let span = source.span;
        match zun_natives::resolve("array", "arrayFrom") {
            Some((id, _)) => hir::Expr {
                kind: hir::ExprKind::CallBuiltin {
                    id,
                    args: vec![Self::box_to_any(source)],
                },
                ty: Ty::Array,
                span,
            },
            None => source,
        }
    }

    /// `apply`/`Reflect.apply`/`Reflect.construct` argument lists: an Array passes
    /// through; any other object is read as an array-like (no iteration).
    pub(crate) fn array_like_to_array(&mut self, source: hir::Expr) -> hir::Expr {
        if source.ty == Ty::Array || source.ty.is_error() {
            return source;
        }
        let span = source.span;
        match zun_natives::resolve("array", "arrayFromArgumentList") {
            Some((id, _)) => hir::Expr {
                kind: hir::ExprKind::CallBuiltin {
                    id,
                    args: vec![Self::box_to_any(source)],
                },
                ty: Ty::Array,
                span,
            },
            None => source,
        }
    }

    /// Resolve a `collections`-module native, reporting a missing intrinsic.
    pub(in crate::check) fn resolve_collection(&mut self, span: Span, name: &str) -> Option<u32> {
        match zun_natives::resolve("collections", name) {
            Some((id, _)) => Some(id),
            None => {
                self.error(span, format!("missing collections intrinsic `{name}`"));
                None
            }
        }
    }

    /// Lower `str.replace(search, fn)` / `str.replaceAll(search, fn)`.
    pub(in crate::check) fn replace_with_function(
        &mut self,
        span: Span,
        search: hir::Expr,
        receiver: hir::Expr,
        callback: hir::Expr,
        all: bool,
    ) -> hir::Expr {
        let Some((id, _)) = zun_natives::resolve("collections", "replaceFn") else {
            self.error(span, "missing collection intrinsic `replaceFn`");
            return self.poison(span);
        };
        let flag = hir::Expr {
            kind: hir::ExprKind::Boolean(all),
            ty: Ty::Boolean,
            span,
        };
        hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![search, receiver, callback, flag],
            },
            ty: Ty::String,
            span,
        }
    }

    /// Recognise a simple type guard over an untyped (`any`) local and return
    /// the local's name, slot and narrowed type: `typeof x === "string" |
    /// "number" | "boolean"` and `Array.isArray(x)`.
    pub(in crate::check) fn type_guard_narrowing(
        &self,
        cx: &FunctionCx,
        cond: &ast::Expr,
    ) -> Option<(String, hir::LocalSlot, Ty)> {
        let (ident, narrowed) = match cond {
            ast::Expr::Binary {
                op: ast::BinaryOp::Eq,
                lhs,
                rhs,
                ..
            } => {
                let (typeof_side, literal_side) = match (&**lhs, &**rhs) {
                    (ast::Expr::Unary { .. }, ast::Expr::String { .. }) => (&**lhs, &**rhs),
                    (ast::Expr::String { .. }, ast::Expr::Unary { .. }) => (&**rhs, &**lhs),
                    _ => return None,
                };
                let ast::Expr::Unary {
                    op: ast::UnaryOp::Typeof,
                    operand,
                    ..
                } = typeof_side
                else {
                    return None;
                };
                let ast::Expr::Ident(name) = &**operand else {
                    return None;
                };
                let ast::Expr::String { value, .. } = literal_side else {
                    return None;
                };
                let narrowed = match value.as_str() {
                    "string" => Ty::String,
                    "number" => Ty::F64,
                    "boolean" => Ty::Boolean,
                    _ => return None,
                };
                (*name, narrowed)
            }
            ast::Expr::StaticMethodCall {
                class,
                method,
                args,
                ..
            } if self.text(class) == "Array"
                && self.text(method) == "isArray"
                && args.len() == 1 =>
            {
                let ast::Expr::Ident(name) = &args[0] else {
                    return None;
                };
                (*name, Ty::Array)
            }
            ast::Expr::MethodCall {
                receiver,
                method,
                args,
                ..
            } if matches!(&**receiver, ast::Expr::Ident(class) if self.text(class) == "Array")
                && self.text(method) == "isArray"
                && args.len() == 1 =>
            {
                let ast::Expr::Ident(name) = &args[0] else {
                    return None;
                };
                (*name, Ty::Array)
            }
            _ => return None,
        };
        let name = self.text(&ident).to_string();
        let slot = cx.lookup(&name)?;
        if cx.locals[slot as usize] != Ty::Any || cx.boxed.contains(&slot) {
            return None;
        }
        Some((name, slot, narrowed))
    }

    /// Box a checked value to `Any` unless it already is (or is poisoned).
    /// Unbox a dynamic value flowing into a typed primitive position so the
    /// destination holds the primitive itself (not an `Any` carrier).
    pub(in crate::check) fn unbox_to(value: hir::Expr, target: Ty) -> hir::Expr {
        // A typed-array element read flowing into a numeric slot is a `number`
        // there: the read narrows to the typed `Get` (an out-of-range index is
        // its placeholder), exactly as it was before the read was typed `any`.
        let value = if matches!(target, Ty::F64 | Ty::F32) || target.is_int() {
            Self::narrow_element_read(value)
        } else {
            value
        };
        if value.ty == Ty::Any && matches!(target, Ty::F64 | Ty::Boolean | Ty::String) {
            let span = value.span;
            return hir::Expr {
                kind: hir::ExprKind::Convert {
                    value: Box::new(value),
                },
                ty: target,
                span,
            };
        }
        value
    }

    /// Whether `class` is one of the prelude's, used at `span` by the program: it
    /// may give a built-in object properties its class does not have.
    pub(in crate::check) fn is_foreign_prelude_class(&self, class: u32, span: Span) -> bool {
        self.prelude_start != u32::MAX
            && self.span_is_user_code(span)
            && self
                .classes
                .get(class as usize)
                .is_some_and(|info| info.span_start >= self.prelude_start)
    }

    /// The AST of `void 0`, the `undefined` value.
    pub(in crate::check) fn undefined_ast(&self, span: Span) -> ast::Expr {
        ast::Expr::Unary {
            op: ast::UnaryOp::Void,
            operand: Box::new(ast::Expr::Number { value: 0.0, span }),
            span,
        }
    }

    pub(in crate::check) fn box_to_any(value: hir::Expr) -> hir::Expr {
        if value.ty == Ty::Any || value.ty.is_error() {
            value
        } else {
            let span = value.span;
            hir::Expr {
                kind: hir::ExprKind::BoxAny {
                    value: Box::new(value),
                },
                ty: Ty::Any,
                span,
            }
        }
    }

    /// Whether a read of the module-scope local `name` (in slot `slot`) must go
    /// through the realm store because a function body assigns that global.
    pub(in crate::check) fn reads_through_global(
        &self,
        cx: &FunctionCx,
        name: &str,
        slot: hir::LocalSlot,
    ) -> bool {
        // KNOWN GAP, measured and left alone. A closure written *above* a
        // module-level `let` resolves the name through `global_get_expr`,
        // because the binding is not in scope yet, while a module-level read
        // below the declaration uses the local slot. The two can disagree:
        // `const o = { f() { n++ } }; let n = 0; o.f();` leaves `n` at 0 for
        // the module read while the closure sees 1. It costs two lines of
        // `proxy-invariants-and-integrity`.
        //
        // Routing every module-field read through the field fixes that repro
        // and breaks 19 fixtures (288 -> 269 of 304), so the field is NOT the
        // authoritative home for every such binding and the real fix is to stop
        // the two paths choosing different storage in the first place.
        cx.is_module_scope
            && self.fn_mutated_globals.contains(name)
            && cx.scopes.get(1).and_then(|s| s.get(name).copied()) == Some(slot)
            && (matches!(
                cx.locals[slot as usize],
                Ty::Any
                    | Ty::F64
                    | Ty::Boolean
                    | Ty::String
                    | Ty::Array
                    | Ty::Map
                    | Ty::Set
                    | Ty::DynamicObject
                    | Ty::Instance(_)
            ) || (cx.locals[slot as usize] == Ty::Function(hir::DYNAMIC_FUNCTION)
                && self.reassigned_fn_names.contains(name)))
    }

    /// A `Ty::String` HIR literal.
    pub(in crate::check) fn string_literal(text: String, span: Span) -> hir::Expr {
        hir::Expr {
            kind: hir::ExprKind::String(text),
            ty: Ty::String,
            span,
        }
    }

    /// The static field of the synthetic module type that holds `name`, with
    /// the type declared for it, when the binding lives there.
    fn module_field(&self, name: &str) -> Option<(u16, Ty)> {
        let slot = *self.module_global_fields.get(name)?;
        Some((slot, self.module_field_layout[slot as usize].ty))
    }

    pub(in crate::check) fn global_set_expr(
        &self,
        name: &str,
        value: hir::Expr,
        span: Span,
    ) -> hir::Expr {
        // A binding that lives in the module type is stored at its slot.
        if let Some((field_slot, declared)) = self.module_field(name) {
            return hir::Expr {
                kind: hir::ExprKind::StaticFieldSet {
                    class: self.module_field_class,
                    field_slot,
                    value: Box::new(Self::unbox_to(value, declared)),
                },
                ty: declared,
                span,
            };
        }
        let (id, _) = zun_natives::resolve("realm", "moduleSet")
            .expect("moduleSet intrinsic must exist");
        hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![
                    Self::string_literal(name.to_string(), span),
                    Self::box_to_any(value),
                    hir::Expr {
                        kind: hir::ExprKind::Boolean(false),
                        ty: Ty::Boolean,
                        span,
                    },
                ],
            },
            ty: Ty::Any,
            span,
        }
    }

    /// `globalGet(name)` — read a module global. A binding whose declared type
    /// is a value type nothing ever assigns to is unboxed to that type, so the
    /// local that receives it is a JIT value type rather than `any`.
    pub(in crate::check) fn global_get_expr(&self, name: &str, span: Span) -> hir::Expr {
        // A binding nothing assigns to, initialised from a literal, folds to
        // that literal: no lookup, and the reading method stays JIT-eligible.
        if let Some(value) = self.module_global_consts.get(name).copied() {
            return match value {
                super::Literal::Num(value) => hir::Expr {
                    kind: hir::ExprKind::Number(value),
                    ty: Ty::F64,
                    span,
                },
                super::Literal::Bool(value) => hir::Expr {
                    kind: hir::ExprKind::Boolean(value),
                    ty: Ty::Boolean,
                    span,
                },
            };
        }
        // A binding that lives in the module type is read from its slot: a
        // fixed-slot load the translator lowers, not a lookup by name.
        if let Some((field_slot, declared)) = self.module_field(name) {
            return hir::Expr {
                kind: hir::ExprKind::StaticFieldGet {
                    class: self.module_field_class,
                    field_slot,
                },
                ty: declared,
                span,
            };
        }
        let (id, _) = zun_natives::resolve("collections", "globalGet")
            .expect("globalGet intrinsic must exist");
        let read = hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![Self::string_literal(name.to_string(), span)],
            },
            ty: Ty::Any,
            span,
        };
        match self.module_global_types.get(name).copied() {
            Some(ty) => Self::unbox_to(read, ty),
            None => read,
        }
    }
}
