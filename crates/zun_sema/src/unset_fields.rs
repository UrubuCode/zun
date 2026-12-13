//! Fields that are declared with a type and may be read before they are set.
//!
//! `class Node { next: Node; }` gives `next` the type `Node`, but a new object
//! has `undefined` in it until something is stored. A slot of a number, string
//! or class instance has no such value, so a field like this one keeps the
//! dynamic slot unless the constructor of its class always sets it.

use super::Checker;
use zun_syntax::ast::{self, Expr, Stmt};

/// Whether a new object may be seen with nothing in `field`, the declaration of
/// the class at `class_index`.
pub(crate) fn may_be_unset(
    checker: &Checker<'_>,
    program: &ast::Program,
    class_index: usize,
    field: &ast::ClassField,
) -> bool {
    let is_void = matches!(
        field.initializer.as_deref(),
        Some(Expr::Unary { op: ast::UnaryOp::Void, span, .. }) if *span == field.name.span
    );
    let info = &checker.classes[class_index];
    // Without the prelude this is a fragment for the engine itself, whose
    // classes are the typed layouts they spell.
    let of_program = checker.prelude_start != u32::MAX && info.span_start < checker.prelude_start;
    if !is_void || field.is_static || !of_program {
        return false;
    }
    let name = checker.text(&field.name);
    // One slot serves every declaration of the name along a chain, and it has
    // one representation: the first declaration decides it.
    let declares = |class: usize| {
        program.classes[class]
            .fields
            .iter()
            .any(|other| !other.is_static && checker.text(&other.name) == name)
    };
    let bases: Vec<Option<u32>> = checker.classes.iter().map(|info| info.base).collect();
    let descends = |from: usize, to: usize| {
        let mut at = bases[from];
        let mut hops = 0;
        while let Some(base) = at.filter(|_| hops <= bases.len()) {
            if base as usize == to {
                return true;
            }
            at = bases[base as usize];
            hops += 1;
        }
        false
    };
    let shared = !field.is_private
        && (0..program.classes.len()).any(|other| {
            other != class_index
                && (descends(class_index, other) || descends(other, class_index))
                && declares(other)
        });
    if shared {
        return false;
    }
    let constructor = program.classes[class_index]
        .methods
        .iter()
        .find(|method| !method.is_static && checker.text(&method.name) == "constructor");
    !constructor.is_some_and(|it| sets(checker, &it.body.statements, name))
}

/// Whether the program deletes a property of the name of `field`, which is
/// declared by one of its own classes.
pub(crate) fn may_be_deleted(checker: &Checker<'_>, class_index: usize, field: &ast::ClassField) -> bool {
    checker.prelude_start != u32::MAX
        && checker.classes[class_index].span_start < checker.prelude_start
        && !field.is_static
        && !field.is_private
        && checker.deleted_names.contains(checker.text(&field.name))
}

/// Whether running `statements` to their end always stores `this.name`.
fn sets(checker: &Checker<'_>, statements: &[Stmt], name: &str) -> bool {
    statements.iter().any(|statement| match statement {
        Stmt::Expr(value) => stores(checker, value, name),
        Stmt::If { cond, then_block, else_block, .. } => {
            matches!(cond, Expr::Bool { value: true, .. }) && sets(checker, &then_block.statements, name)
                || sets(checker, &then_block.statements, name)
                    && else_block
                        .as_ref()
                        .is_some_and(|block| sets(checker, &block.statements, name))
        }
        _ => false,
    })
}

/// Whether `value` is `this.name = ...`, or a chain of assignments with it.
fn stores(checker: &Checker<'_>, value: &Expr, name: &str) -> bool {
    match value {
        Expr::FieldAssign { object, field, value, .. } => {
            matches!(object.as_ref(), Expr::Ident(it) if checker.text(it) == "this")
                && checker.text(field) == name
                || stores(checker, value, name)
        }
        Expr::PrivateFieldAssign { object, field, value, .. } => {
            matches!(object.as_ref(), Expr::Ident(it) if checker.text(it) == "this")
                && checker.text(field) == name
                || stores(checker, value, name)
        }
        Expr::Assign { value, .. } => stores(checker, value, name),
        _ => false,
    }
}
