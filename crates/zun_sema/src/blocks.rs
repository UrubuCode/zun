use super::{Checker, FunctionCx, Scope};
use crate::hir;
use zun_syntax::ast;

impl<'a> Checker<'a> {
    /// The source position `rest[0]` stands for when deciding which classes
    /// were declared above it. A hoisted declaration (a reassigned top-level
    /// function, or a nested `var`) runs at the head of the module but keeps
    /// the span of where it was written, so it stands for the earliest
    /// statement still to come. Taking its own span ran the static initializers
    /// of every class above that point before the `const`s they read.
    fn flush_position(rest: &[ast::Stmt]) -> Option<u32> {
        let own = Self::stmt_start(&rest[0])?;
        let hoistable = matches!(
            &rest[0],
            ast::Stmt::Let {
                init: ast::Expr::Function(_)
                    | ast::Expr::Unary {
                        op: ast::UnaryOp::Void,
                        ..
                    },
                ..
            }
        );
        if !hoistable {
            return Some(own);
        }
        rest[1..]
            .iter()
            .filter_map(Self::stmt_start)
            .chain([own])
            .min()
    }

    pub(super) fn check_block(
        &mut self,
        cx: &mut FunctionCx,
        block: &ast::Block,
    ) -> Vec<hir::Stmt> {
        cx.scopes.push(Scope::new());
        // The names this block declares lexically, for the temporal dead zone
        // (see `FunctionCx::in_dead_zone`). Popped with the scope.
        let lexical: std::collections::HashSet<String> = block
            .statements
            .iter()
            .filter_map(|statement| match statement {
                // Only a binding written `let x` / `const x`. The AST does not
                // record the declaration kind, and a `var`, a function or a
                // class declaration also reaches here as a `Let`: `var` has no
                // dead zone at all, and the others are left alone rather than
                // guessed at. A later declarator of a list (`let a, b`) is not
                // matched either, which errs on the side of not throwing.
                ast::Stmt::Let { name, .. }
                    if zun_syntax::ast::synthetic_ident_text(*name).is_none()
                        && name.span.start < zun_syntax::ast::SYNTHETIC_NAME_BASE
                        && self
                            .source
                            .get(..name.span.start as usize)
                            .map(str::trim_end)
                            .is_some_and(|before| {
                                ["let", "const"].iter().any(|keyword| {
                                    before.strip_suffix(keyword).is_some_and(|rest| {
                                        !rest.ends_with(|c: char| {
                                            c.is_alphanumeric() || c == '_' || c == '$'
                                        })
                                    })
                                })
                            }) =>
                {
                    Some(self.text(name).to_string())
                }
                _ => None,
            })
            .collect();
        cx.pending_lexical.push((cx.scopes.len() - 1, lexical));
        let mut stmts: Vec<hir::Stmt> = Vec::with_capacity(block.statements.len());
        self.declare_forward_captures(cx, block, &mut stmts);
        for (index, statement) in block.statements.iter().enumerate() {
            // Static initializers of classes declared above this statement run
            // here, in declaration order, with the module bindings in scope.
            if cx.is_module_scope && cx.scopes.len() == 2 && !self.pending_static_classes.is_empty()
            {
                if let Some(start) = Self::flush_position(&block.statements[index..]) {
                    while let Some(&class_idx) = self.pending_static_classes.front() {
                        if self.classes[class_idx as usize].span_start >= start {
                            break;
                        }
                        self.pending_static_classes.pop_front();
                        let init = self.class_static_initializers(cx, class_idx);
                        stmts.extend(init);
                    }
                }
            }
            let lowered = self.check_stmt(cx, statement);
            // A top-level `let`/`const` stays a typed local, but is also mirrored
            // to the realm global store so function bodies can read it via
            // `globalGet` (JS module scope). The mirror reads the local back, so
            // its value and type in `<main>` are unaffected.
            if cx.is_module_scope && cx.scopes.len() == 2 {
                if let ast::Stmt::Let { name, .. } = statement {
                    let name_text = self.text(name).to_string();
                    if self.module_globals.contains(&name_text)
                        && self.globals_read_in_functions.contains(&name_text)
                    {
                        if let hir::Stmt::Let { slot, init: _ }
                        | hir::Stmt::BoxedLet { slot, init: _ } = &lowered
                        {
                            let slot = *slot;
                            let slot_ty = cx.locals[slot as usize];
                            // Function values ride the global object function slot (see
                            // `globalSet`), so function-valued bindings are mirrored too and
                            // callable from other functions.
                            {
                                let span = name.span;
                                let read = hir::Expr {
                                    kind: if cx.boxed.contains(&slot) {
                                        hir::ExprKind::CellLoad { slot }
                                    } else {
                                        hir::ExprKind::Local(slot)
                                    },
                                    ty: slot_ty,
                                    span,
                                };
                                stmts.push(lowered);
                                stmts.push(hir::Stmt::Expr(
                                    self.global_set_expr(&name_text, read, span),
                                ));
                                continue;
                            }
                        }
                    }
                }
            }
            stmts.push(lowered);
            // The names a top-level destructuring binds are module globals too.
            if let (ast::Stmt::Destructure { pattern, .. }, true) =
                (statement, cx.is_module_scope && cx.scopes.len() == 2)
            {
                let mut names = Vec::new();
                super::forward_captures::pattern_names(pattern, &mut |name| {
                    names.push((self.text(name).to_string(), name.span));
                });
                for (name, span) in names {
                    if !self.globals_read_in_functions.contains(&name) {
                        continue;
                    }
                    let Some(slot) = cx.lookup(&name) else {
                        continue;
                    };
                    let read = hir::Expr {
                        kind: if cx.boxed.contains(&slot) {
                            hir::ExprKind::CellLoad { slot }
                        } else {
                            hir::ExprKind::Local(slot)
                        },
                        ty: cx.locals[slot as usize],
                        span,
                    };
                    stmts.push(hir::Stmt::Expr(self.global_set_expr(&name, read, span)));
                }
            }
        }
        // Anything still pending (a declaration at the tail) runs at the end.
        if cx.is_module_scope && cx.scopes.len() == 2 {
            while !self.pending_static_classes.is_empty() {
                let class_idx = self
                    .pending_static_classes
                    .pop_front()
                    .expect("pending static class");
                let init = self.class_static_initializers(cx, class_idx);
                stmts.extend(init);
            }
        }
        cx.scopes.pop();
        cx.pending_lexical.pop();
        stmts
    }
}
