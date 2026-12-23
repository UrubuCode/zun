//! Bindings an earlier closure reads: `const f = () => w; const w = 5; f()`.
//!
//! A block binding exists from the head of its block; only a read before its
//! declaration has run throws. A closure written above the declaration
//! therefore captures a cell created at the block head. The cell starts with
//! the "uninitialized" mark, the declaration stores the value, and the closure
//! tests for the mark on each read, so calling it too early is still a
//! ReferenceError. Direct reads are decided statically (`in_dead_zone`).

use super::*;

impl Checker<'_> {
    /// Create the cells of the bindings `block` declares below a closure that
    /// reads them.
    pub(super) fn declare_forward_captures(
        &mut self,
        cx: &mut FunctionCx,
        block: &ast::Block,
        out: &mut Vec<hir::Stmt>,
    ) {
        // A module-level binding is reached through the realm store instead.
        if cx.is_module_scope && cx.scopes.len() == 2 {
            return;
        }
        let Some(&mark) = self.by_name.get("__zunUninitialized") else {
            return;
        };
        // The bindings declared after the first statement, with where.
        let mut later: Vec<(String, usize, Span)> = Vec::new();
        for (index, statement) in block.statements.iter().enumerate().skip(1) {
            let mut add = |name: &ast::Name| {
                let text = self.text(name);
                let known = cx.scopes.last().is_some_and(|scope| scope.contains_key(text))
                    || later.iter().any(|(seen, ..)| seen == text);
                if !known {
                    later.push((text.to_string(), index, name.span));
                }
            };
            match statement {
                ast::Stmt::Let { name, .. } => add(name),
                ast::Stmt::Destructure { pattern, .. } => pattern_names(pattern, &mut add),
                // A block-local `class` has a dead zone too (§15.7.14
                // evaluates it with its binding uninitialised), but it is
                // hoisted out of the statement list, so there is no
                // `Stmt::Let` to key on. What it does leave at its position is
                // the declaration-site marker, carrying the class name -- that
                // is the declaration for dead-zone purposes.
                ast::Stmt::Expr(ast::Expr::Call { callee, args, .. })
                    if self.text(callee) == ast::CLASS_SITE_MARKER =>
                {
                    if let Some(ast::Expr::String { value, span }) = args.first() {
                        let known = cx
                            .scopes
                            .last()
                            .is_some_and(|scope| scope.contains_key(value.as_str()))
                            || later.iter().any(|(seen, ..)| seen == value);
                        if !known {
                            later.push((value.clone(), index, *span));
                        }
                    }
                }
                _ => {}
            }
        }
        if later.is_empty() {
            return;
        }
        // Resolve each to a throwaway slot, then walk the block once: a binding
        // a closure mentions before its own statement needs the cell.
        let locals_len = cx.locals.len();
        cx.scopes.push(Scope::new());
        for (name, ..) in &later {
            cx.declare(name, Ty::Any);
        }
        let mut uses = CaptureUse {
            nested_only: true,
            ..CaptureUse::default()
        };
        let mut names: Vec<(String, Span)> = Vec::new();
        let mut seen = 0;
        let last = later.iter().map(|(_, index, _)| *index).max().unwrap_or(0);
        for (index, statement) in block.statements[..last].iter().enumerate() {
            self.collect_capture_stmt(cx, &HashSet::new(), statement, &mut uses);
            for &slot in &uses.slots[seen..] {
                let Some((name, declared_at, span)) =
                    (slot as usize).checked_sub(locals_len).and_then(|at| later.get(at))
                else {
                    continue;
                };
                if index < *declared_at {
                    names.push((name.clone(), *span));
                }
            }
            seen = uses.slots.len();
        }
        cx.scopes.pop();
        cx.locals.truncate(locals_len);
        for (name, span) in names {
            let slot = cx.declare(&name, Ty::Any);
            cx.boxed.insert(slot);
            cx.mutated.insert(slot);
            cx.forward_slots.insert(slot);
            cx.forward_pending.insert(slot);
            if let Some((_, lexical)) = cx.pending_lexical.last_mut() {
                lexical.insert(name);
            }
            out.push(hir::Stmt::BoxedLet {
                slot,
                init: hir::Expr {
                    kind: hir::ExprKind::Call {
                        func: mark,
                        args: Vec::new(),
                    },
                    ty: Ty::Any,
                    span,
                },
            });
        }
    }

    /// The forward cell the declaration of `name` in the current scope fills.
    pub(super) fn forward_slot(&self, cx: &FunctionCx, name: &ast::Name) -> Option<hir::LocalSlot> {
        let slot = cx.scopes.last()?.get(self.text(name)).copied()?;
        cx.forward_pending.contains(&slot).then_some(slot)
    }

    /// The declaration itself: store the initializer's value in the cell.
    pub(super) fn check_forward_let(
        &mut self,
        cx: &mut FunctionCx,
        slot: hir::LocalSlot,
        annotation: Option<&ast::TypeAnnotation>,
        init: &ast::Expr,
    ) -> hir::Stmt {
        let mut value = self.check_expr(cx, init);
        self.closure_self_name = None;
        cx.forward_pending.remove(&slot);
        let span = value.span;
        if let Some(declared) = annotation.map(|ty| self.resolve_annotation(ty)) {
            coerce_numeric_literal(&mut value, declared);
            if !declared.is_error()
                && !value.ty.is_error()
                && !self.is_assignable(value.ty, declared)
            {
                self.error(
                    span,
                    format!(
                        "initializer type {:?} does not match declared type {declared:?}",
                        value.ty
                    ),
                );
            }
        }
        Self::store_forward(slot, value)
    }

    /// `slot = value`, the store that initializes a forward cell.
    pub(super) fn store_forward(slot: hir::LocalSlot, value: hir::Expr) -> hir::Stmt {
        let span = value.span;
        hir::Stmt::Expr(hir::Expr {
            kind: hir::ExprKind::CellStore {
                slot,
                value: Box::new(Self::box_to_any(value)),
            },
            ty: Ty::Any,
            span,
        })
    }

    /// `read`, the load of the captured `name`, checked for the mark when the
    /// capture may run before its declaration.
    pub(super) fn forward_capture_read(
        &self,
        cx: &FunctionCx,
        name: &str,
        read: hir::Expr,
    ) -> hir::Expr {
        if !cx.forward_captures.contains(name) {
            return read;
        }
        let Some(&func) = self.by_name.get("__zunInitialized") else {
            return read;
        };
        let span = read.span;
        hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args: vec![read, Self::string_literal(name.to_string(), span)],
            },
            ty: Ty::Any,
            span,
        }
    }

    /// `value`, about to be stored into the captured `name`: checked for the
    /// mark like a read, and after the right-hand side has run (§9.1.1.1.5).
    /// `cell` loads the binding's current content.
    pub(super) fn forward_capture_write(
        &self,
        cx: &FunctionCx,
        name: &str,
        cell: hir::Expr,
        value: hir::Expr,
    ) -> hir::Expr {
        if !cx.forward_captures.contains(name) {
            return value;
        }
        let Some(&func) = self.by_name.get("__zunAssignInitialized") else {
            return value;
        };
        let span = value.span;
        hir::Expr {
            kind: hir::ExprKind::Call {
                func,
                args: vec![
                    Self::box_to_any(value),
                    cell,
                    Self::string_literal(name.to_string(), span),
                ],
            },
            ty: Ty::Any,
            span,
        }
    }

    /// Make `by_name` answer as the code at source position `at` sees it: the
    /// program and the prelude may each have a `max`.
    pub(super) fn enter_scope_of(&mut self, at: u32) {
        let in_prelude = at >= self.prelude_start;
        for (name, &hidden) in &self.hidden_prelude_functions {
            let function = if in_prelude {
                Some(hidden)
            } else {
                self.user_functions.get(name).copied().flatten()
            };
            match function {
                Some(function) => self.by_name.insert(name.clone(), function),
                None => self.by_name.remove(name),
            };
        }
    }

    /// Whether a binding inferred as `ty` still holds a `ty` after a store of a
    /// `stored` value. An `any` may be anything, so it does not.
    pub(super) fn store_keeps_type(&self, stored: Ty, ty: Ty) -> bool {
        stored == ty || (stored != Ty::Any && self.is_assignable(stored, ty))
    }

    /// The names `function` assigns that may belong to the module: a parameter
    /// or a binding of the body's own block is the function's. (A name declared
    /// only in a nested block is kept: the body may still assign the outer one.)
    pub(super) fn collect_assigned_outer_names(
        &self,
        function: &ast::Function,
        assigned: &mut HashSet<String>,
    ) {
        let mut names = HashSet::new();
        self.collect_mutated_names(&function.body.statements, &mut names);
        for parameter in &function.params {
            names.remove(self.text(&parameter.name));
        }
        for statement in &function.body.statements {
            match statement {
                ast::Stmt::Let { name, .. } => {
                    names.remove(self.text(name));
                }
                ast::Stmt::Destructure { pattern, .. } => pattern_names(pattern, &mut |name| {
                    names.remove(self.text(name));
                }),
                _ => {}
            }
        }
        assigned.extend(names);
    }

    /// Every name the statements of one function body declare, at any block
    /// depth, without entering nested functions.
    pub(super) fn declared_names(&self, statements: &[ast::Stmt], names: &mut HashSet<String>) {
        for statement in statements {
            match statement {
                ast::Stmt::Let { name, .. } => {
                    names.insert(self.text(name).to_string());
                }
                ast::Stmt::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    self.declared_names(&then_block.statements, names);
                    if let Some(block) = else_block {
                        self.declared_names(&block.statements, names);
                    }
                }
                ast::Stmt::While { body, .. } | ast::Stmt::DoWhile { body, .. } => {
                    self.declared_names(&body.statements, names);
                }
                ast::Stmt::For {
                    init,
                    extra_init,
                    body,
                    ..
                } => {
                    if let Some(init) = init {
                        self.declared_names(std::slice::from_ref(init), names);
                    }
                    self.declared_names(extra_init, names);
                    self.declared_names(&body.statements, names);
                }
                ast::Stmt::Destructure { pattern, .. } => pattern_names(pattern, &mut |name| {
                    names.insert(self.text(name).to_string());
                }),
                ast::Stmt::ForOf { pattern, body, .. } | ast::Stmt::ForIn { pattern, body, .. } => {
                    pattern_names(pattern, &mut |name| {
                        names.insert(self.text(name).to_string());
                    });
                    self.declared_names(&body.statements, names);
                }
                ast::Stmt::Switch { cases, .. } => {
                    for case in cases {
                        self.declared_names(&case.body.statements, names);
                    }
                }
                ast::Stmt::Try {
                    body,
                    catches,
                    finally,
                    ..
                } => {
                    self.declared_names(&body.statements, names);
                    for catch in catches {
                        names.insert(self.text(&catch.binding).to_string());
                        self.declared_names(&catch.body.statements, names);
                    }
                    if let Some(block) = finally {
                        self.declared_names(&block.statements, names);
                    }
                }
                ast::Stmt::Labeled { statement, .. } => {
                    self.declared_names(std::slice::from_ref(statement), names);
                }
                _ => {}
            }
        }
    }
}

/// Call `add` with every name `pattern` binds.
pub(super) fn pattern_names(pattern: &ast::Pattern, add: &mut impl FnMut(&ast::Name)) {
    match pattern {
        ast::Pattern::Ident { name, .. } => add(name),
        ast::Pattern::Array { elements, rest, .. } => {
            for element in elements.iter().flatten() {
                pattern_names(&element.pattern, add);
            }
            if let Some(rest) = rest {
                pattern_names(rest, add);
            }
        }
        ast::Pattern::Object {
            properties, rest, ..
        } => {
            for property in properties {
                pattern_names(&property.value, add);
            }
            if let Some(rest) = rest {
                pattern_names(rest, add);
            }
        }
    }
}
