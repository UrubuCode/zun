//! Typed-array element locals: keep `const b = bytes[i]` an `f64` slot unless a
//! use observes it.
//!
//! A typed-array element read is typed `any` (`undefined` outside the view). A
//! local initialised from one and never reassigned is typed like the read, so
//! every numeric use narrows it (`Convert(F64){Local}`, see
//! `Checker::narrow_typed_element`). When *every* use of the local is such a
//! narrowing, nothing can observe the `undefined`: this pass then reads the
//! element as a `number` at the declaration (the exact shape an eager `number`
//! read had) and makes the slot an `f64`, so a byte loop pays neither a boxed
//! slot nor an `any` thunk per element.
//!
//! A single use that is not a narrowing leaves the slot an `any`. That is
//! boxing into an `any`, `typeof`, string conversion, `??`, an equality against
//! `undefined`/`null`/another read, `Number.isNaN`, a closure capture, an
//! assignment: anything that could tell `undefined` from `NaN`. Missing a
//! narrowing costs speed, never correctness.

use super::*;
use crate::loop_counters::{expr_children, parts};
use hir::{Expr, ExprKind, LocalSlot, Stmt};

/// Mentions of one candidate slot in a body.
#[derive(Default)]
struct Uses {
    /// Declarations (`let` / `const`).
    lets: usize,
    /// Reads wrapped in the `Convert(F64)` of a numeric consumer.
    narrowed: usize,
    /// Any other mention: the slot is observed (or written) there.
    other: usize,
}

/// Promote the typed-element locals of every function and closure body.
pub(super) fn promote_typed_element_locals(program: &mut hir::Program) {
    for function in &mut program.functions {
        if function.is_async || function.is_generator {
            continue;
        }
        promote_body(&mut function.locals, &mut function.body);
    }
    for closure in &mut program.closures {
        if closure.is_async || closure.is_generator {
            continue;
        }
        promote_body(&mut closure.locals, &mut closure.body);
    }
}

fn promote_body(locals: &mut [Ty], body: &mut [Stmt]) {
    let mut uses: HashMap<LocalSlot, Uses> = HashMap::new();
    find_candidates(body, locals, &mut uses);
    if uses.is_empty() {
        return;
    }
    tally_stmts(body, &mut uses);
    let promoted: HashSet<LocalSlot> = uses
        .iter()
        .filter(|(_, u)| u.lets == 1 && u.other == 0)
        .map(|(slot, _)| *slot)
        .collect();
    if promoted.is_empty() {
        return;
    }
    rewrite_stmts(body, &promoted);
    for slot in promoted {
        locals[slot as usize] = Ty::F64;
    }
}

/// Every `let` of an `any` slot initialised from an element read.
fn find_candidates(stmts: &mut [Stmt], locals: &[Ty], uses: &mut HashMap<LocalSlot, Uses>) {
    for stmt in stmts {
        if let Stmt::Let { slot, init } = stmt {
            if locals.get(*slot as usize) == Some(&Ty::Any)
                && Checker::any_element_read_kind(init).is_some()
            {
                uses.entry(*slot).or_default();
            }
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for child in children {
            find_candidates(std::slice::from_mut(child), locals, uses);
        }
    }
}

fn tally_stmts(stmts: &mut [Stmt], uses: &mut HashMap<LocalSlot, Uses>) {
    for stmt in stmts {
        // `m = <number>;` as a statement: a write the slot can absorb as an `f64`.
        if let Stmt::Expr(Expr {
            kind: ExprKind::Assign { slot, value },
            ..
        }) = stmt
        {
            if uses.contains_key(slot) && assigns_a_number(value) {
                tally_expr(value, uses);
                continue;
            }
        }
        match stmt {
            Stmt::Let { slot, .. } => {
                if let Some(u) = uses.get_mut(slot) {
                    u.lets += 1;
                }
            }
            Stmt::BoxedLet { slot, .. } => mark_other(uses, *slot),
            Stmt::ForOf {
                binding,
                iterator_slot,
                ..
            } => {
                mark_other(uses, *binding);
                mark_other(uses, *iterator_slot);
            }
            Stmt::Try { catches, .. } => {
                for catch in catches.iter() {
                    mark_other(uses, catch.slot);
                }
            }
            _ => {}
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for expr in exprs {
            tally_expr(expr, uses);
        }
        for child in children {
            tally_stmts(std::slice::from_mut(child), uses);
        }
    }
}

fn mark_other(uses: &mut HashMap<LocalSlot, Uses>, slot: LocalSlot) {
    if let Some(u) = uses.get_mut(&slot) {
        u.other += 1;
    }
}

fn tally_expr(expr: &mut Expr, uses: &mut HashMap<LocalSlot, Uses>) {
    match &expr.kind {
        ExprKind::Convert { value }
            if expr.ty == Ty::F64
                && value.ty == Ty::Any
                && matches!(value.kind, ExprKind::Local(slot) if uses.contains_key(&slot)) =>
        {
            let ExprKind::Local(slot) = value.kind else {
                unreachable!("matched above");
            };
            if let Some(u) = uses.get_mut(&slot) {
                u.narrowed += 1;
            }
            return;
        }
        ExprKind::Local(slot)
        | ExprKind::Assign { slot, .. }
        | ExprKind::CellStore { slot, .. }
        | ExprKind::CellLoad { slot }
        | ExprKind::CellRef { slot } => mark_other(uses, *slot),
        ExprKind::NewWithConstructor {
            result_slot: Some(slot),
            ..
        } => mark_other(uses, *slot),
        _ => {}
    }
    for child in expr_children(expr) {
        tally_expr(child, uses);
    }
}

fn rewrite_stmts(stmts: &mut [Stmt], promoted: &HashSet<LocalSlot>) {
    for stmt in stmts {
        if let Stmt::Expr(assign) = stmt {
            if let ExprKind::Assign { slot, value } = &mut assign.kind {
                if promoted.contains(slot) {
                    take_number(value);
                    rewrite_expr(value, promoted);
                    assign.ty = Ty::F64;
                    continue;
                }
            }
        }
        if let Stmt::Let { slot, init } = stmt {
            if promoted.contains(slot) {
                let span = init.span;
                let read = std::mem::replace(
                    init,
                    Expr {
                        kind: ExprKind::Error,
                        ty: Ty::Error,
                        span,
                    },
                );
                *init = Checker::narrow_element_read(read);
            }
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for expr in exprs {
            rewrite_expr(expr, promoted);
        }
        for child in children {
            rewrite_stmts(std::slice::from_mut(child), promoted);
        }
    }
}

fn rewrite_expr(expr: &mut Expr, promoted: &HashSet<LocalSlot>) {
    if let ExprKind::Convert { value } = &mut expr.kind {
        if let ExprKind::Local(slot) = value.kind {
            if promoted.contains(&slot) {
                value.ty = Ty::F64;
                let local = std::mem::replace(
                    &mut **value,
                    Expr {
                        kind: ExprKind::Error,
                        ty: Ty::Error,
                        span: expr.span,
                    },
                );
                *expr = local;
                return;
            }
        }
    }
    for child in expr_children(expr) {
        rewrite_expr(child, promoted);
    }
}

/// Whether the value stored by `m = value;` is a number as it stands: an
/// un-narrowed element read, or an expression the checker already typed `number`
/// (possibly boxed for the `any` slot).
fn assigns_a_number(value: &Expr) -> bool {
    match &value.kind {
        ExprKind::BoxAny { value: inner } => inner.ty == Ty::F64 || inner.ty.is_int() || inner.ty == Ty::F32,
        _ => {
            Checker::any_element_read_kind(value).is_some()
                || value.ty == Ty::F64
                || value.ty.is_int()
                || value.ty == Ty::F32
        }
    }
}

/// Turn a value accepted by [`assigns_a_number`] into an `f64` expression: the
/// element read narrows to its typed shape, a box is dropped, and a sized number
/// widens.
fn take_number(value: &mut Expr) {
    let span = value.span;
    let taken = std::mem::replace(
        value,
        Expr {
            kind: ExprKind::Error,
            ty: Ty::Error,
            span,
        },
    );
    let unboxed = match taken.kind {
        ExprKind::BoxAny { value: inner } => *inner,
        _ => taken,
    };
    let narrowed = Checker::narrow_element_read(unboxed);
    *value = if narrowed.ty == Ty::F64 {
        narrowed
    } else {
        Expr {
            kind: ExprKind::Convert {
                value: Box::new(narrowed),
            },
            ty: Ty::F64,
            span,
        }
    };
}
