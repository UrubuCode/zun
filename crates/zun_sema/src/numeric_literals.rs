use super::*;

pub(super) fn is_number_literal(expr: &hir::Expr) -> bool {
    matches!(expr.kind, hir::ExprKind::Number(_)) && expr.ty == Ty::F64
}

fn fits_int(v: f64, k: IntKind) -> bool {
    if v.fract() != 0.0 {
        return false;
    }
    let (lo, hi) = int_range(k);
    v >= lo && v <= hi
}

fn int_range(k: IntKind) -> (f64, f64) {
    if k.signed {
        let hi = 2f64.powi(k.bits as i32 - 1);
        (-hi, hi - 1.0)
    } else {
        (0.0, 2f64.powi(k.bits as i32) - 1.0)
    }
}

/// Whether a `null` literal meeting `expected` is the zero handle of a class
/// reference rather than the `null` value of an `any`.
///
/// Only a class instance has a nullable reference representation; `any` keeps
/// the tagged `null`, and every other type (`string`, `number`, an array, …)
/// has no null of its own, so such a `null` stays the dynamic one and the
/// assignment is a dynamic store.
pub(super) fn null_is_reference(expected: Ty) -> bool {
    matches!(expected, Ty::Instance(_))
}

pub(super) fn coerce_numeric_literal(expr: &mut hir::Expr, expected: Ty) {
    // A `null` literal takes its representation from the slot it flows into.
    // Sema is the only place that knows this, so it records it in the literal's
    // type; `zun_ilgen` turns it into the `const.null` kind operand and neither
    // tier has to re-derive it.
    if matches!(expr.kind, hir::ExprKind::Null)
        && expr.ty == Ty::Any
        && null_is_reference(expected)
    {
        expr.ty = expected;
        return;
    }
    // Untyped (JS) values flowing into a declared `string`/`boolean` slot are
    // unboxed implicitly, as TypeScript treats `any` as assignable to anything.
    if expr.ty == Ty::Any && matches!(expected, Ty::String | Ty::Boolean) {
        let span = expr.span;
        let inner = std::mem::replace(
            expr,
            hir::Expr {
                kind: hir::ExprKind::Null,
                ty: Ty::Any,
                span,
            },
        );
        *expr = hir::Expr {
            kind: hir::ExprKind::Convert {
                value: Box::new(inner),
            },
            ty: expected,
            span,
        };
        return;
    }
    // JS `number` (f64) and the 64-bit timestamp type used by Date interchange
    // implicitly: a non-literal i64 widens to a `number` parameter and a
    // `number` narrows to an i64 slot (`new Date(ms)`).
    // A signed 32-bit integer (an `indexOf` result, a loop counter) widens to
    // the `u64` index parameter of the integer-typed String natives.
    if !is_number_literal(expr)
        && matches!(
            (expr.ty, expected),
            (
                Ty::Int(IntKind {
                    bits: 32,
                    signed: true
                }),
                Ty::Int(IntKind {
                    bits: 64,
                    signed: false
                })
            )
        )
    {
        let span = expr.span;
        let inner = std::mem::replace(
            expr,
            hir::Expr {
                kind: hir::ExprKind::Null,
                ty: Ty::Any,
                span,
            },
        );
        *expr = hir::Expr {
            kind: hir::ExprKind::Convert {
                value: Box::new(inner),
            },
            ty: expected,
            span,
        };
        return;
    }
    if !is_number_literal(expr)
        && matches!(
            (expr.ty, expected),
            (Ty::Int(_), Ty::F64)
                | (
                    Ty::F64,
                    Ty::Int(IntKind {
                        bits: 64,
                        signed: true
                    })
                )
        )
    {
        let span = expr.span;
        let inner = std::mem::replace(
            expr,
            hir::Expr {
                kind: hir::ExprKind::Null,
                ty: Ty::Any,
                span,
            },
        );
        *expr = hir::Expr {
            kind: hir::ExprKind::Convert {
                value: Box::new(inner),
            },
            ty: expected,
            span,
        };
        return;
    }
    if !is_number_literal(expr) {
        return;
    }
    let v = match expr.kind {
        hir::ExprKind::Number(v) => v,
        _ => return,
    };
    match expected {
        Ty::Float(_) => expr.ty = expected,
        Ty::Int(k) if fits_int(v, k) => expr.ty = expected,
        _ => {}
    }
}

pub(super) fn unify_numeric_literal(a: &mut hir::Expr, b: &mut hir::Expr) {
    // `p == null` where `p` is a class reference compares two references; the
    // literal takes the reference representation so the IL says so.
    let is_null = |e: &hir::Expr| matches!(e.kind, hir::ExprKind::Null) && e.ty == Ty::Any;
    if is_null(b) && null_is_reference(a.ty) {
        b.ty = a.ty;
        return;
    }
    if is_null(a) && null_is_reference(b.ty) {
        a.ty = b.ty;
        return;
    }
    if (a.ty.is_int() || a.ty.is_float()) && is_number_literal(b) {
        coerce_numeric_literal(b, a.ty);
    } else if (b.ty.is_int() || b.ty.is_float()) && is_number_literal(a) {
        coerce_numeric_literal(a, b.ty);
    }
}
