//! Typed-array element reads: the un-narrowed `any` form and its narrowing.
//!
//! `view[i]` on a typed array is `undefined` outside the view, so its honest
//! static type is `any`. That is the same decision `number[]` already makes
//! (see `type_number_array_reads`): the read is typed `any` and every consumer
//! that would convert it to a number anyway narrows it back, so the arithmetic
//! path stays typed and JIT-lowerable and only a read that is *observed*
//! (`console.log`, `typeof`, `=== undefined`, `??`, string concatenation, ...)
//! pays for the `any`.
//!
//! The un-narrowed form is `CallBuiltin <kind>ArrayGetAny`. The narrowed form is
//! exactly the shape an eager `number` read had:
//! `Convert(F64){CallBuiltin <kind>ArrayGet}`. A consumer that forgets to
//! narrow gets the `any` read, which is correct; it costs speed, never
//! correctness.
//!
//! An *index* position narrows too, but converts through `numberToIndex`: a plain `conv`
//! turns the `NaN` of an out-of-range read into index 0 and `t[u[9]]` would read `t[0]`.
//! `numberToIndex` sends it out of range instead (see `coerce_index_literal`).

use crate::check::*;
use crate::hir::BufferViewKind;

impl Checker<'_> {
    /// The typed-array view kind of an un-narrowed element read, or `None` for
    /// any other expression.
    pub(in crate::check) fn any_element_read_kind(expr: &hir::Expr) -> Option<BufferViewKind> {
        if expr.ty != Ty::Any {
            return None;
        }
        let hir::ExprKind::CallBuiltin { id, args } = &expr.kind else {
            return None;
        };
        let Ty::BufferView(kind) = args.first()?.ty else {
            return None;
        };
        let (native, _, _) = crate::typed_arrays::method(kind, "getAny")?;
        (zun_natives::by_id(*id)?.name == native).then_some(kind)
    }

    /// `coerce_numeric_literal` for an index position.
    ///
    /// An element read (or a local bound to one) used as an index is narrowed to a
    /// `number`, which keeps the access typed and the method compiled, and then
    /// converted by `numberToIndex`. That is the ordinary `number -> u64`
    /// conversion except for `NaN`: the narrowed value of an out-of-range read must
    /// be out of range as an index too, never element 0 (`t[undefined]`, `t[NaN]`
    /// and `t[-1]` all read `undefined`). The shared conversion is left alone.
    /// Whether the key `array[index]` uses may name a property and not an element.
    pub(in crate::check) fn names_no_element(index: &hir::Expr) -> bool {
        let literal = |expr: &hir::Expr| match expr.kind {
            hir::ExprKind::Number(value) => Some(value),
            _ => None,
        };
        let value = match &index.kind {
            hir::ExprKind::Unary { op: ast::UnaryOp::Neg, operand, .. } => literal(operand).map(|it| -it),
            _ => literal(index),
        };
        matches!(index.ty, Ty::Symbol | Ty::String | Ty::Boolean)
            || value.is_some_and(|it| it < 0.0 || it.fract() != 0.0 || it >= f64::from(u32::MAX))
    }

    pub(in crate::check) fn coerce_index_literal(
        cx: &FunctionCx,
        index: &mut hir::Expr,
        expected: Ty,
    ) {
        if !Self::is_typed_element_read(cx, index) {
            coerce_numeric_literal(index, expected);
            return;
        }
        let span = index.span;
        let read = std::mem::replace(
            index,
            hir::Expr {
                kind: hir::ExprKind::Null,
                ty: Ty::Any,
                span,
            },
        );
        let number = Self::narrow_typed_element(cx, read);
        let Some((id, _)) = zun_natives::resolve("typedArrayAny", "numberToIndex") else {
            unreachable!("`numberToIndex` is registered with the typed-array natives");
        };
        *index = hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![number],
            },
            ty: Ty::Int(IntKind::U64),
            span,
        };
    }

    /// Whether the elements of `kind` are 64-bit integers, which JavaScript
    /// reads as BigInts.
    pub(in crate::check) fn is_wide_element(kind: BufferViewKind) -> bool {
        matches!(
            crate::typed_arrays::method(kind, "get"),
            Some((_, Ty::Int(k), _)) if k.bits > 32
        )
    }

    /// The un-narrowed read of `object[index]`, or the operands handed back for a
    /// kind that has no such read.
    pub(in crate::check) fn typed_element_any_read(
        kind: BufferViewKind,
        object: hir::Expr,
        index: hir::Expr,
        span: Span,
    ) -> Result<hir::Expr, (hir::Expr, hir::Expr)> {
        let any_read = crate::typed_arrays::method(kind, "getAny")
            .and_then(|(native, _, _)| zun_natives::resolve("typedArrayAny", native));
        let (false, Some((id, _))) = (Self::is_wide_element(kind), any_read) else {
            return Err((object, index));
        };
        Ok(hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![object, index],
            },
            ty: Ty::Any,
            span,
        })
    }

    /// Narrow an un-narrowed element read to `number`: the typed `Get` of the
    /// kind, widened (exactly) to `f64`. Anything else is returned unchanged.
    ///
    /// An out-of-range read becomes the typed placeholder (`NaN`), which is what
    /// every numeric consumer would have made of `undefined` anyway.
    pub(in crate::check) fn narrow_element_read(expr: hir::Expr) -> hir::Expr {
        let Some(kind) = Self::any_element_read_kind(&expr) else {
            return expr;
        };
        let span = expr.span;
        let hir::ExprKind::CallBuiltin { args, .. } = expr.kind else {
            unreachable!("`any_element_read_kind` matched a builtin call");
        };
        let Some((native, ret, _)) = crate::typed_arrays::method(kind, "get") else {
            unreachable!("every kind with a `getAny` has a `get`");
        };
        let Some((id, _)) = zun_natives::resolve("buffer", native) else {
            unreachable!("every `get` is a `zun:buffer` intrinsic");
        };
        let read = hir::Expr {
            kind: hir::ExprKind::CallBuiltin { id, args },
            ty: ret,
            span,
        };
        match ret {
            Ty::F32 => hir::Expr {
                kind: hir::ExprKind::Convert {
                    value: Box::new(read),
                },
                ty: Ty::F64,
                span,
            },
            Ty::Int(_) => widen_js_number(read),
            _ => read,
        }
    }

    /// Whether `expr` is a typed-array element read, or a local bound to one
    /// that is never reassigned (see `FunctionCx::typed_elements`).
    pub(in crate::check) fn is_typed_element_read(cx: &FunctionCx, expr: &hir::Expr) -> bool {
        expr.ty == Ty::Any
            && (Self::any_element_read_kind(expr).is_some()
                || matches!(expr.kind, hir::ExprKind::Local(slot) if cx.typed_elements.contains(&slot))
                || Self::is_numeric_conditional(cx, expr))
    }

    /// A conditional whose every arm is an element read or a boxed number
    /// (`c ? a[i] : 10`). The checker boxes the arms to `any` because their types
    /// differ, so the result is `any`; a numeric consumer narrows each arm instead
    /// (`undefined` and `NaN` are the same to it), which keeps `s += c ? a[i] : 10`
    /// typed. An arm that is anything else (a string, say) disqualifies it.
    fn is_numeric_conditional(cx: &FunctionCx, expr: &hir::Expr) -> bool {
        let hir::ExprKind::Conditional {
            when_true,
            when_false,
            ..
        } = &expr.kind
        else {
            return false;
        };
        let arm = |arm: &hir::Expr| match &arm.kind {
            hir::ExprKind::BoxAny { value } => {
                value.ty == Ty::F64 || value.ty.is_int() || value.ty == Ty::F32
            }
            _ => Self::is_typed_element_read(cx, arm),
        };
        arm(when_true) && arm(when_false)
    }

    /// Narrow `expr` to `number` when it is a typed-array element read (or a
    /// local bound to one, or a conditional over such arms); anything else is
    /// returned unchanged.
    pub(in crate::check) fn narrow_typed_element(cx: &FunctionCx, expr: hir::Expr) -> hir::Expr {
        if !Self::is_typed_element_read(cx, &expr) {
            return expr;
        }
        if Self::any_element_read_kind(&expr).is_some() {
            Self::narrow_element_read(expr)
        } else if matches!(expr.kind, hir::ExprKind::Conditional { .. }) {
            Self::narrow_numeric_conditional(cx, expr)
        } else {
            Self::unbox_to(expr, Ty::F64)
        }
    }

    /// Rebuild a conditional accepted by [`Self::is_numeric_conditional`] as an `f64`.
    fn narrow_numeric_conditional(cx: &FunctionCx, expr: hir::Expr) -> hir::Expr {
        let span = expr.span;
        let hir::ExprKind::Conditional {
            condition,
            when_true,
            when_false,
        } = expr.kind
        else {
            unreachable!("matched a conditional");
        };
        let narrow_arm = |arm: hir::Expr| -> hir::Expr {
            match arm.kind {
                hir::ExprKind::BoxAny { value } => {
                    if value.ty == Ty::F64 {
                        *value
                    } else {
                        let span = value.span;
                        hir::Expr {
                            kind: hir::ExprKind::Convert { value },
                            ty: Ty::F64,
                            span,
                        }
                    }
                }
                _ => Self::narrow_typed_element(cx, arm),
            }
        };
        hir::Expr {
            kind: hir::ExprKind::Conditional {
                condition,
                when_true: Box::new(narrow_arm(*when_true)),
                when_false: Box::new(narrow_arm(*when_false)),
            },
            ty: Ty::F64,
            span,
        }
    }
}
