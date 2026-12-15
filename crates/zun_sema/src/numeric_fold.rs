//! Folding `any` arithmetic over operands that are statically `number`.
//!
//! `a + b` on two values the checker typed `any` lowers to the dynamic `addAny`
//! intrinsic, and an `any` operand of `-`, `*`, `/`, `%`, `<`, ... lowers to a
//! `numberCoerce*` call or a comparison over boxes. When the operand is a
//! `BoxAny` of an `f64`-typed expression that machinery is a round trip: the
//! value is boxed only to be taken apart again, and the answer is the ordinary
//! `f64` operation boxed once.
//!
//! ```text
//! convert(addAny(box x, box y))          ==>   x + y            (f64)
//! addAny(box x, box y)                   ==>   box(x + y)
//! numberCoerce[Strict](box x)            ==>   x
//! compare(box x, box y), looseEquals(..) ==>   compare(x, y)
//! ```
//!
//! # Where this lives, and why
//!
//! The proof obligation is "both operands are `f64`". That is a fact about the
//! *types* the checker assigned, and HIR is the last place it is visible
//! directly: by IL generation a `box.any` is an opcode on a stack and the type
//! of its operand has to be re-derived by a dataflow pass; in `zun_codegen` the
//! same pass would have to be written again, per tier, over a bytecode that has
//! forgotten the source types. Doing it here also means the *IL changes*, so the
//! interpreter and the JIT execute the same cheaper instructions and equivalence
//! holds by construction -- the same argument [`crate::scalar_literals`] makes.
//!
//! # The proof
//!
//! Prove-or-bail. An operand is accepted only when it is literally
//! `BoxAny { value }` with `value.ty == Ty::F64`. Everything else -- an `any`
//! local, a call result, a property read, a `string`, an object, an `Int`/`Float`
//! sized number -- is left exactly as written, so every hazard that needs a
//! runtime look at the value stays on the runtime path:
//!
//! * a number object, a `valueOf` object, a `Symbol.toPrimitive` object and a
//!   string that coerces are all *`any`-typed*, never `BoxAny` of an `f64`, so
//!   they never match;
//! * the folded operation is the very `add.f64`/`sub.f64`/... that `x + y` on two
//!   `number` locals compiles to today, so `-0`, `NaN`, `Infinity`, rounding
//!   (`0.1 + 0.2`) and overflow are whatever the typed path already answers, and
//!   an integer-valued double stays a double (`addAny` itself produces an `F64`
//!   float, see `add_any::add_numbers`);
//! * an `f64` operand cannot throw when coerced, so no coercion that happens
//!   today is skipped, and operand evaluation order (left, then right) is kept.
//!
//! Sized numbers (`i32`, `f32`, ...) are deliberately not folded: boxing one
//! keeps its kind, and the answer to `+` on it is decided at run time.
//!
//! `ZUN_NO_NUMERIC_FOLD=1` turns the pass off, read once per compilation, so an
//! A/B comparison can run inside one binary.

use crate::hir::{BinaryOp, Expr, ExprKind, Program, Stmt, Ty};
use crate::loop_counters::{expr_children, parts};

/// What the pass did, by form.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FoldReport {
    /// `addAny(box x, box y)` rewritten to `box(x + y)`.
    pub adds: usize,
    /// `numberCoerce[Strict](box x)` rewritten to `x`.
    pub coercions: usize,
    /// A comparison or loose equality over two boxes rewritten to the typed form.
    pub comparisons: usize,
    /// `convert(box x)` back to `f64` rewritten to `x`.
    pub unboxes: usize,
}

/// Intrinsic ids the pass recognises.
struct Ids {
    add_any: u32,
    number_coerce: u32,
    number_coerce_strict: u32,
    loose_equals: u32,
}

impl Ids {
    fn resolve() -> Option<Self> {
        let id = |name| zun_natives::resolve("collections", name).map(|(id, _)| id);
        Some(Self {
            add_any: id("addAny")?,
            number_coerce: id("numberCoerce")?,
            number_coerce_strict: id("numberCoerceStrict")?,
            loose_equals: id("looseEquals")?,
        })
    }
}

/// Fold boxed-`f64` arithmetic in every function, closure and default value.
pub fn fold_numeric_any(program: &mut Program) -> FoldReport {
    let mut report = FoldReport::default();
    // Debugging and A/B switch: `ZUN_NO_NUMERIC_FOLD=1` leaves every operation
    // as written.
    if std::env::var_os("ZUN_NO_NUMERIC_FOLD").is_some() {
        return report;
    }
    let Some(ids) = Ids::resolve() else {
        return report;
    };
    for function in &mut program.functions {
        fold_body(&mut function.body, &ids, &mut report);
        for default in function.defaults.iter_mut().flatten() {
            fold_expr(default, &ids, &mut report);
        }
    }
    for closure in &mut program.closures {
        fold_body(&mut closure.body, &ids, &mut report);
        for default in closure.defaults.iter_mut().flatten() {
            fold_expr(default, &ids, &mut report);
        }
    }
    report
}

fn fold_body(stmts: &mut [Stmt], ids: &Ids, report: &mut FoldReport) {
    for stmt in stmts {
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for expr in exprs {
            fold_expr(expr, ids, report);
        }
        for child in children {
            fold_body(std::slice::from_mut(child), ids, report);
        }
    }
}

/// `expr` when it is `box.any` of an `f64`-typed expression.
fn boxed_f64(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::BoxAny { value } if value.ty == Ty::F64)
}

/// Take the inner `f64` expression out of a `BoxAny` that [`boxed_f64`] accepted.
fn unbox(expr: Expr) -> Expr {
    match expr.kind {
        ExprKind::BoxAny { value } => *value,
        _ => unreachable!("checked by boxed_f64"),
    }
}

fn is_comparison(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge
            | BinaryOp::Eq
            | BinaryOp::Ne
    )
}

/// Post-order: children first, so `addAny(addAny(box a, box b)', box c)` sees the
/// inner sum as a `BoxAny` by the time the outer one is looked at.
fn fold_expr(expr: &mut Expr, ids: &Ids, report: &mut FoldReport) {
    for child in expr_children(expr) {
        fold_expr(child, ids, report);
    }
    let span = expr.span;
    let ty = expr.ty;
    match &mut expr.kind {
        ExprKind::CallBuiltin { id, args } if *id == ids.add_any => {
            if args.len() == 2 && args.iter().all(boxed_f64) {
                let mut args = std::mem::take(args).into_iter();
                let (lhs, rhs) = (unbox(args.next().unwrap()), unbox(args.next().unwrap()));
                let sum = Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    },
                    ty: Ty::F64,
                    span,
                };
                expr.kind = ExprKind::BoxAny {
                    value: Box::new(sum),
                };
                report.adds += 1;
            }
        }
        ExprKind::CallBuiltin { id, args }
            if (*id == ids.number_coerce || *id == ids.number_coerce_strict)
                && ty == Ty::F64
                && args.len() == 1
                && boxed_f64(&args[0]) =>
        {
            let inner = unbox(args.pop().unwrap());
            *expr = inner;
            report.coercions += 1;
        }
        ExprKind::CallBuiltin { id, args }
            if *id == ids.loose_equals
                && ty == Ty::Boolean
                && args.len() == 2
                && args.iter().all(boxed_f64) =>
        {
            // `==` between two numbers is `===`.
            let mut args = std::mem::take(args).into_iter();
            let (lhs, rhs) = (unbox(args.next().unwrap()), unbox(args.next().unwrap()));
            expr.kind = ExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
            report.comparisons += 1;
        }
        ExprKind::Binary { op, lhs, rhs }
            if is_comparison(*op)
                && ty == Ty::Boolean
                && boxed_f64(lhs)
                && boxed_f64(rhs) =>
        {
            let (l, r) = (
                std::mem::replace(&mut **lhs, placeholder(span)),
                std::mem::replace(&mut **rhs, placeholder(span)),
            );
            **lhs = unbox(l);
            **rhs = unbox(r);
            report.comparisons += 1;
        }
        ExprKind::Convert { value }
            if ty == Ty::F64 && value.ty == Ty::Any && boxed_f64(value) =>
        {
            let inner = unbox(std::mem::replace(&mut **value, placeholder(span)));
            *expr = inner;
            report.unboxes += 1;
        }
        _ => {}
    }
}

fn placeholder(span: zun_common::Span) -> Expr {
    Expr {
        kind: ExprKind::Error,
        ty: Ty::Error,
        span,
    }
}
