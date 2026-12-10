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
    // A widened integer meeting an integer slot narrows back for free.
    narrow_js_number(expr, expected);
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

pub(super) fn unify_numeric_literal(a: &mut hir::Expr, b: &mut hir::Expr, comparison: bool) {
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
    // A widened integer (a typed-array element read) meeting a real integer
    // re-narrows to it, so `h ^ bytes[i]` stays an integer operation.
    if unify_widened_with_int(a, b) || unify_widened_with_int(b, a) {
        return;
    }
    // A comparison of a widened integer against an integral literal that fits
    // its kind is an integer comparison (`s.indexOf(x) >= 0`).
    if comparison {
        if narrow_against_literal(a, b) || narrow_against_literal(b, a) {
            return;
        }
    }
    if (a.ty.is_int() || a.ty.is_float()) && is_number_literal(b) {
        coerce_numeric_literal(b, a.ty);
    } else if (b.ty.is_int() || b.ty.is_float()) && is_number_literal(a) {
        coerce_numeric_literal(a, b.ty);
    }
}

/// The integer kind of a widened JS number (`Convert` of a sized integer to
/// `f64`), if `expr` is one.
fn widened_int(expr: &hir::Expr) -> Option<IntKind> {
    if expr.ty != Ty::F64 {
        return None;
    }
    match &expr.kind {
        hir::ExprKind::Convert { value } => match value.ty {
            Ty::Int(k) => Some(k),
            _ => None,
        },
        _ => None,
    }
}

/// Give a sized-integer expression the static type TypeScript says it has,
/// `number` (f64), by wrapping it in a `Convert`. The conversion is kept in the
/// HIR so the IL stays `call.builtin N; conv`, and so [`narrow_js_number`] can
/// undo it for free wherever an integer is demanded.
pub(super) fn widen_js_number(expr: hir::Expr) -> hir::Expr {
    if !expr.ty.is_int() {
        return expr;
    }
    let span = expr.span;
    hir::Expr {
        kind: hir::ExprKind::Convert {
            value: Box::new(expr),
        },
        ty: Ty::F64,
        span,
    }
}

/// Undo [`widen_js_number`] when `expected` is an integer type: the widened
/// value is replaced by the inner integer (re-converted int-to-int when the
/// kinds differ). Anything else is left untouched.
pub(super) fn narrow_js_number(expr: &mut hir::Expr, expected: Ty) {
    let Ty::Int(to) = expected else { return };
    // An un-narrowed typed-array element read is a `number` here: narrow it to
    // its widened shape first, so it narrows straight back to the element type.
    if Checker::any_element_read_kind(expr).is_some() {
        let span = expr.span;
        let read = std::mem::replace(
            expr,
            hir::Expr {
                kind: hir::ExprKind::Null,
                ty: Ty::Any,
                span,
            },
        );
        *expr = Checker::narrow_element_read(read);
    }
    let Some(from) = widened_int(expr) else {
        return;
    };
    let span = expr.span;
    let old = std::mem::replace(
        expr,
        hir::Expr {
            kind: hir::ExprKind::Null,
            ty: Ty::Any,
            span,
        },
    );
    let hir::ExprKind::Convert { value } = old.kind else {
        unreachable!("widened_int matched a Convert")
    };
    let inner = *value;
    *expr = if from == to {
        inner
    } else {
        hir::Expr {
            kind: hir::ExprKind::Convert {
                value: Box::new(inner),
            },
            ty: expected,
            span,
        }
    };
}

/// Whether every value of `from` is a value of `to`, so narrowing `from` into
/// `to` cannot change a value.
fn int_contains(to: IntKind, from: IntKind) -> bool {
    let (to_lo, to_hi) = int_range(to);
    let (from_lo, from_hi) = int_range(from);
    to_lo <= from_lo && from_hi <= to_hi
}

/// Unify a widened JS number `w` against an integer-typed operand `other`.
///
/// When the widened integer fits `other`'s kind, it narrows back and the
/// operation stays integral — the point of keeping the widening undoable.
/// When it does not, narrowing would truncate, and TypeScript says the
/// expression is `number` anyway: `other` widens instead, exactly, and the
/// operation is the `f64` one JavaScript performs. A 64-bit `other` cannot
/// widen exactly, so it is left for the mixed-width diagnostic to reject.
/// Whether anything changed is returned.
fn unify_widened_with_int(w: &mut hir::Expr, other: &mut hir::Expr) -> bool {
    let (Some(from), Ty::Int(to)) = (widened_int(w), other.ty) else {
        return false;
    };
    if int_contains(to, from) {
        narrow_js_number(w, other.ty);
        return true;
    }
    if to.bits > 32 {
        return false;
    }
    let span = other.span;
    let placeholder = hir::Expr {
        kind: hir::ExprKind::Null,
        ty: Ty::Any,
        span,
    };
    *other = widen_js_number(std::mem::replace(other, placeholder));
    true
}

/// Narrow the widened integer `w` and retype the number literal `lit` to its
/// integer kind when the literal is integral and fits. Whether anything changed
/// is returned.
fn narrow_against_literal(w: &mut hir::Expr, lit: &mut hir::Expr) -> bool {
    let (Some(k), true) = (widened_int(w), is_number_literal(lit)) else {
        return false;
    };
    let hir::ExprKind::Number(v) = lit.kind else {
        return false;
    };
    if !fits_int(v, k) {
        return false;
    }
    narrow_js_number(w, Ty::Int(k));
    lit.ty = Ty::Int(k);
    true
}
