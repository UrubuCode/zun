use super::{Checker, FunctionCx, Signature};
use crate::hir;
use zun_common::Span;

impl<'a> Checker<'a> {
    /// Pad omitted trailing optional arguments with the null sentinel consumed
    /// by the callee's default-parameter prologue.
    pub(super) fn pad_default_args(
        &mut self,
        args: &mut Vec<hir::Expr>,
        sig: &Signature,
        span: Span,
    ) {
        let required = sig.params.len().saturating_sub(sig.optional_count);
        if args.len() < required || args.len() > sig.params.len() {
            self.error(
                span,
                format!(
                    "`{}` expects {} to {} argument(s), found {}",
                    sig.name,
                    required,
                    sig.params.len(),
                    args.len()
                ),
            );
            return;
        }
        while args.len() < sig.params.len() {
            let ty = sig.params[args.len()];
            args.push(missing_arg(ty, span));
        }
    }
}

impl Checker<'_> {
    /// Tell `func`, when its body reads `arguments`, how many arguments the call
    /// wrote: the evaluation of the last one carries the count, since omitted
    /// parameters are filled in and surplus ones are gathered.
    pub(super) fn announce_argument_count(
        &mut self,
        func: hir::FuncIndex,
        args: &mut Vec<hir::Expr>,
        count: usize,
    ) {
        if !self.arguments_functions.contains(&func) {
            return;
        }
        let Some((id, _)) = zun_natives::resolve("collections", "setCallArgc") else {
            return;
        };
        let Some(last) = args.pop() else {
            return;
        };
        let (ty, span) = (last.ty, last.span);
        let count = hir::Expr {
            kind: hir::ExprKind::Number(count as f64),
            ty: hir::Ty::F64,
            span,
        };
        args.push(hir::Expr {
            kind: hir::ExprKind::CallBuiltin {
                id,
                args: vec![last, count],
            },
            ty,
            span,
        });
    }
}

/// How many arguments a call writes, for [`Checker::announce_argument_count`].
/// A spread makes it unknown, and no parameter was omitted then: any count past
/// the ones passed says so.
pub(super) fn written_arguments(args: &[zun_syntax::ast::Expr]) -> usize {
    if args.iter().any(|arg| matches!(arg, zun_syntax::ast::Expr::Spread { .. })) {
        return u32::MAX as usize;
    }
    args.len()
}

/// The placeholder for an omitted argument: undefined for dynamic params (so
/// an explicit null is distinguishable and does not trigger the default),
/// the null sentinel for typed params.
pub(super) fn missing_arg(ty: hir::Ty, span: Span) -> hir::Expr {
    if ty == hir::Ty::Any {
        hir::Expr {
            kind: hir::ExprKind::Unary {
                op: hir::UnaryOp::Void,
                operand: Box::new(hir::Expr {
                    kind: hir::ExprKind::Null,
                    ty: hir::Ty::Any,
                    span,
                }),
            },
            ty: hir::Ty::Any,
            span,
        }
    } else {
        hir::Expr {
            kind: hir::ExprKind::Null,
            ty,
            span,
        }
    }
}

impl Checker<'_> {
    /// JavaScript evaluates every argument and ignores those past the declared
    /// parameters. Cut `args` to `max`, keeping the evaluation of the rest (in
    /// order, after the kept ones). With nothing kept to carry them, the
    /// effects are returned for the caller to run before the call.
    #[must_use]
    pub(super) fn drop_extra_args(
        &mut self,
        cx: &mut FunctionCx,
        args: &mut Vec<hir::Expr>,
        max: usize,
    ) -> Vec<hir::Expr> {
        if args.len() <= max {
            return Vec::new();
        }
        let effects: Vec<hir::Expr> = args
            .split_off(max)
            .into_iter()
            .filter(|arg| !evaluates_silently(arg))
            .collect();
        if effects.is_empty() {
            return effects;
        }
        let Some(last) = args.pop() else {
            return effects;
        };
        let (ty, span) = (last.ty, last.span);
        let (slot, _) = self.synthetic_local(cx, ty);
        let kept = hir::Expr {
            kind: hir::ExprKind::Local(slot),
            ty,
            span,
        };
        let store = hir::Expr {
            kind: hir::ExprKind::Assign {
                slot,
                value: Box::new(last),
            },
            ty,
            span,
        };
        args.push(run_before(store, run_all_before(effects, kept)));
        Vec::new()
    }
}

/// `value`, evaluated after `effect`.
fn run_before(effect: hir::Expr, value: hir::Expr) -> hir::Expr {
    let (ty, span) = (value.ty, value.span);
    hir::Expr {
        kind: hir::ExprKind::Sequence {
            effect: Box::new(effect),
            value: Box::new(value),
        },
        ty,
        span,
    }
}

/// `value`, evaluated after every one of `effects` in order.
pub(super) fn run_all_before(effects: Vec<hir::Expr>, value: hir::Expr) -> hir::Expr {
    effects
        .into_iter()
        .rev()
        .fold(value, |value, effect| run_before(effect, value))
}

/// Whether evaluating `expr` can be neither observed nor fail.
fn evaluates_silently(expr: &hir::Expr) -> bool {
    matches!(
        expr.kind,
        hir::ExprKind::Number(_)
            | hir::ExprKind::String(_)
            | hir::ExprKind::Boolean(_)
            | hir::ExprKind::Null
            | hir::ExprKind::Local(_)
            | hir::ExprKind::CellLoad { .. }
            | hir::ExprKind::FunctionRef { .. }
    )
}
