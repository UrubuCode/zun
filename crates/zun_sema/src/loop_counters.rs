//! Integral loop-counter promotion (study item 5).
//!
//! A `for` loop whose `number` (f64) counter provably only ever holds exact
//! integers is rewritten to count in an `i64` slot. Converting an in-range
//! integral f64 to an integer and back is exact, so no observable result
//! changes; what *can* change a result is the loop bound (`i < 3.5`, `NaN`,
//! `Infinity`, anything past 2^53), so the bound must be proven integral and
//! in range or the loop is left untouched.
//!
//! The HIR is already typed, so the counter's slot is retyped to `Int(I64)` and
//! every read outside the loop header is wrapped in a `Convert` back to `f64`.
//! Surrounding expression types therefore never change.
//!
//! This is prove-or-bail in the spirit of [`crate::prove`], but unlike it this
//! pass mutates. Every rejected loop records a [`PromotionBail`].

use std::collections::HashMap;

use crate::hir::{
    ArrayPart, BinaryOp, CaptureSource, Expr, ExprKind, IntKind, LocalSlot, ObjectEntry,
    ObjectKey, Program, Stmt, Ty,
};

/// Largest magnitude at which every integer is exactly representable as f64.
const EXACT_LIMIT: u64 = 1 << 53;
/// Upper bound on any array or string length (they cannot approach 2^40).
const LENGTH_LIMIT: u64 = 1 << 40;

/// Why a loop counter was not promoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PromotionBail {
    /// The `for` has no single `let`-declared counter in its initializer.
    NoCounter,
    /// The counter is not an `f64` local.
    NotFloat,
    /// The initializer is not a constant integral value.
    NonIntegralInit,
    /// The update is not exactly `counter = counter +/- K` with constant integral K != 0.
    UnsupportedUpdate,
    /// The condition is not a `< <= > >=` comparison of the counter against a bound.
    UnsupportedCondition,
    /// The bound is not provably integral (a literal, a length, or an integer local).
    BoundNotIntegral,
    /// The step direction cannot reach the bound (`i < N` with a negative step, ...).
    DirectionMismatch,
    /// The counter could leave the exactly-representable range.
    RangeNotProven,
    /// The counter lives in a closure cell or is captured by a closure.
    Captured,
    /// The counter is assigned somewhere besides the update.
    AssignedInBody,
    /// The counter is mentioned outside the loop (a hoisted `var`, ...).
    EscapesLoop,
}

/// The outcome of running the pass over a program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromotionReport {
    /// Number of counters promoted to `i64`.
    pub promoted: usize,
    /// Every rejected loop, by reason.
    pub bails: Vec<PromotionBail>,
}

/// Promote integral loop counters in every function and closure body.
pub fn promote_loop_counters(program: &mut Program) -> PromotionReport {
    let mut report = PromotionReport::default();
    // Debugging and A/B switch: `ZUN_NO_COUNTER_PROMOTION=1` leaves every loop as written.
    if std::env::var_os("ZUN_NO_COUNTER_PROMOTION").is_some() {
        return report;
    }
    for function in &mut program.functions {
        if function.is_async || function.is_generator {
            continue;
        }
        promote_body(&mut function.locals, &mut function.body, &mut report);
    }
    for closure in &mut program.closures {
        if closure.is_async || closure.is_generator {
            continue;
        }
        promote_body(&mut closure.locals, &mut closure.body, &mut report);
    }
    report
}

/// Per-slot mention tallies for one region of code.
#[derive(Default, Clone, Copy)]
struct Mentions {
    /// Every mention of any kind.
    total: usize,
    /// `Let` / `BoxedLet` definitions.
    lets: usize,
    /// `Assign` / cell / other write forms.
    assigns: usize,
    /// Cell forms and closure captures.
    captured: bool,
}

#[derive(Default)]
struct Tally {
    slots: HashMap<LocalSlot, Mentions>,
}

impl Tally {
    fn at(&mut self, slot: LocalSlot) -> &mut Mentions {
        let m = self.slots.entry(slot).or_default();
        m.total += 1;
        m
    }
}

fn tally_stmts(stmts: &mut [Stmt], t: &mut Tally) {
    for s in stmts {
        tally_stmt(s, t);
    }
}

fn tally_stmt(stmt: &mut Stmt, t: &mut Tally) {
    match stmt {
        Stmt::Let { slot, .. } => t.at(*slot).lets += 1,
        Stmt::BoxedLet { slot, .. } => {
            let m = t.at(*slot);
            m.lets += 1;
            m.captured = true;
        }
        Stmt::ForOf {
            iterator_slot,
            binding,
            ..
        } => {
            t.at(*iterator_slot).assigns += 1;
            t.at(*binding).assigns += 1;
        }
        Stmt::Try { catches, .. } => {
            for c in catches {
                t.at(c.slot).assigns += 1;
            }
        }
        _ => {}
    }
    let mut exprs = Vec::new();
    let mut stmts = Vec::new();
    parts(stmt, &mut exprs, &mut stmts);
    for e in exprs {
        tally_expr(e, t);
    }
    for s in stmts {
        tally_stmt(s, t);
    }
}

fn tally_expr(expr: &mut Expr, t: &mut Tally) {
    match &mut expr.kind {
        ExprKind::Local(slot) => {
            t.at(*slot);
        }
        ExprKind::Assign { slot, .. } => t.at(*slot).assigns += 1,
        ExprKind::CellLoad { slot } | ExprKind::CellRef { slot } => t.at(*slot).captured = true,
        ExprKind::CellStore { slot, .. } => {
            let m = t.at(*slot);
            m.assigns += 1;
            m.captured = true;
        }
        ExprKind::NewWithConstructor {
            result_slot: Some(slot),
            ..
        } => t.at(*slot).assigns += 1,
        ExprKind::Closure { captures, .. } => {
            for c in captures.iter() {
                t.at(c.capture.outer_slot).captured = true;
                if let CaptureSource::Local(slot) = c.capture.source {
                    t.at(slot).captured = true;
                }
            }
        }
        _ => {}
    }
    for child in expr_children(expr) {
        tally_expr(child, t);
    }
}

fn promote_body(locals: &mut [Ty], body: &mut [Stmt], report: &mut PromotionReport) {
    let mut whole = Tally::default();
    tally_stmts(body, &mut whole);
    let mut cx = Cx {
        locals,
        whole,
        promoted: HashMap::new(),
    };
    visit(body, &mut cx, report);
}

struct Cx<'a> {
    locals: &'a mut [Ty],
    /// Function-wide mention tallies.
    whole: Tally,
    /// Promoted counter slot -> the largest magnitude it can hold.
    promoted: HashMap<LocalSlot, u64>,
}

/// Pre-order walk so an outer counter is promoted before an inner loop's bound
/// is examined (the inner bound can then be the already-integral outer counter).
fn visit(stmts: &mut [Stmt], cx: &mut Cx, report: &mut PromotionReport) {
    for stmt in stmts {
        if let Stmt::For { .. } = stmt {
            match try_promote(stmt, cx) {
                Ok(()) => report.promoted += 1,
                Err(reason) => report.bails.push(reason),
            }
        }
        let mut exprs = Vec::new();
        let mut children = Vec::new();
        parts(stmt, &mut exprs, &mut children);
        // Closure bodies live in `Program::closures`; nested statements only.
        for child in children {
            visit(std::slice::from_mut(child), cx, report);
        }
    }
}

fn float_const(e: &Expr) -> Option<f64> {
    match e.kind {
        ExprKind::Number(v) if e.ty == Ty::F64 && v.is_finite() && v.fract() == 0.0 => Some(v),
        _ => None,
    }
}

/// An exactly representable, non-negative-zero integral constant.
fn integral_const(e: &Expr) -> Option<i64> {
    let v = float_const(e)?;
    if v == 0.0 && v.is_sign_negative() {
        return None;
    }
    (v.abs() <= EXACT_LIMIT as f64).then_some(v as i64)
}

/// A bound proven to be an exact integer, with the largest magnitude it can have.
/// Returns the bound already re-typed to `i64`.
fn integral_bound(e: &Expr, cx: &Cx) -> Option<(Expr, u64)> {
    let i64_ty = Ty::Int(IntKind::I64);
    if let Some(v) = integral_const(e) {
        let mut out = e.clone();
        out.ty = i64_ty;
        return Some((out, v.unsigned_abs()));
    }
    let ExprKind::Convert { value } = &e.kind else {
        return None;
    };
    if e.ty != Ty::F64 {
        return None;
    }
    let max = match (&value.kind, value.ty) {
        // `array.length` / `string.length` are u64-typed and far below 2^40.
        (ExprKind::ArrayLength { .. }, Ty::Int(IntKind { bits: 64, signed: false })) => {
            LENGTH_LIMIT
        }
        (ExprKind::CallBuiltin { id, .. }, Ty::Int(IntKind { bits: 64, signed: false }))
            if zun_natives::resolve("string", "length").map(|(n, _)| n) == Some(*id) =>
        {
            LENGTH_LIMIT
        }
        // A counter an enclosing loop already promoted, at whatever width it
        // chose: its own proven bound is tighter than the generic one below.
        (ExprKind::Local(slot), Ty::Int(_)) if cx.promoted.contains_key(slot) => {
            *cx.promoted.get(slot)?
        }
        // An integer local of at most 32 bits.
        (ExprKind::Local(_), Ty::Int(k)) if k.bits <= 32 => 1u64 << 32,
        _ => return None,
    };
    // A bound that is itself a local must not be written by the loop it bounds.
    // Integral-ness never changes, so re-evaluation per iteration stays exact.
    Some((
        Expr {
            kind: ExprKind::Convert {
                value: value.clone(),
            },
            ty: i64_ty,
            span: e.span,
        },
        max,
    ))
}

fn try_promote(stmt: &mut Stmt, cx: &mut Cx) -> Result<(), PromotionBail> {
    let Stmt::For {
        init,
        cond,
        update,
        ..
    } = stmt
    else {
        unreachable!("try_promote is only called on `for`");
    };
    // 1. The counter.
    let (slot, start) = {
        let Some(init) = init.as_deref() else {
            return Err(PromotionBail::NoCounter);
        };
        let Stmt::Let { slot, init } = init else {
            return Err(PromotionBail::NoCounter);
        };
        if cx.locals.get(*slot as usize) != Some(&Ty::F64) || init.ty != Ty::F64 {
            return Err(PromotionBail::NotFloat);
        }
        let start = integral_const(init).ok_or(PromotionBail::NonIntegralInit)?;
        (*slot, start)
    };
    // 2. The update: `i = i +/- K`.
    let step = {
        let Some(update) = update.as_ref() else {
            return Err(PromotionBail::UnsupportedUpdate);
        };
        let ExprKind::Assign { slot: target, value } = &update.kind else {
            return Err(PromotionBail::UnsupportedUpdate);
        };
        let ExprKind::Binary { op, lhs, rhs } = &value.kind else {
            return Err(PromotionBail::UnsupportedUpdate);
        };
        if *target != slot || !matches!(lhs.kind, ExprKind::Local(s) if s == slot) {
            return Err(PromotionBail::UnsupportedUpdate);
        }
        let k = integral_const(rhs).filter(|k| *k != 0);
        match (op, k) {
            (BinaryOp::Add, Some(k)) => k,
            (BinaryOp::Sub, Some(k)) => -k,
            _ => return Err(PromotionBail::UnsupportedUpdate),
        }
    };
    // 3. The condition: `i <op> bound`.
    let bound_max = {
        let ExprKind::Binary { op, lhs, rhs } = &cond.kind else {
            return Err(PromotionBail::UnsupportedCondition);
        };
        if !matches!(op, BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge)
            || !matches!(lhs.kind, ExprKind::Local(s) if s == slot)
        {
            return Err(PromotionBail::UnsupportedCondition);
        }
        let (_, max) = integral_bound(rhs, cx).ok_or(PromotionBail::BoundNotIntegral)?;
        let upward = matches!(op, BinaryOp::Lt | BinaryOp::Le);
        if upward != (step > 0) {
            return Err(PromotionBail::DirectionMismatch);
        }
        max
    };
    // The counter moves monotonically toward the bound, so it stays within
    // max(|init|, |bound| + |step|), which must remain exactly representable.
    let counter_max = start
        .unsigned_abs()
        .max(bound_max.saturating_add(step.unsigned_abs()));
    if counter_max > EXACT_LIMIT {
        return Err(PromotionBail::RangeNotProven);
    }
    // Narrowest width the proof allows. Width itself costs nothing on x86-64
    // (measured: an i64 counter 126 ms against an i32 counter 127 ms), but a
    // 32-bit counter lets `zun_ilgen` peel the `Convert` back to f64 when the
    // counter feeds a bitwise operator, because that conversion is exact for at
    // most 32 bits while a 64-bit one rounds past 2^53.
    let int_ty = Ty::Int(if counter_max < (1u64 << 31) {
        IntKind::I32
    } else {
        IntKind::I64
    });
    // 4/5/6. Usage: only the init, the update, and reads.
    let mut local = Tally::default();
    tally_stmt(stmt, &mut local);
    let Stmt::For {
        init,
        cond,
        update,
        body,
    } = stmt
    else {
        unreachable!();
    };
    let mine = local.slots.get(&slot).copied().unwrap_or_default();
    if mine.captured {
        return Err(PromotionBail::Captured);
    }
    // Exactly one definition and exactly one assignment (the update).
    if mine.lets != 1 || mine.assigns != 1 {
        return Err(PromotionBail::AssignedInBody);
    }
    if cx.whole.slots.get(&slot).map(|m| m.total) != Some(mine.total) {
        return Err(PromotionBail::EscapesLoop);
    }
    // Rewrite. Header first (integer form), then wrap the remaining reads.
    let Some(Stmt::Let { init: init_expr, .. }) = init.as_deref_mut() else {
        unreachable!();
    };
    init_expr.ty = int_ty;
    let ExprKind::Binary { lhs, rhs, .. } = &mut cond.kind else {
        unreachable!();
    };
    lhs.ty = int_ty;
    let (new_bound, _) = integral_bound(rhs, cx).expect("proven above");
    **rhs = new_bound;
    // `integral_bound` builds the bound at 64 bits; narrow it with the counter.
    // Exact: the counter's proven magnitude bounds the bound's own.
    rhs.ty = int_ty;
    let update_expr = update.as_mut().expect("proven above");
    update_expr.ty = int_ty;
    let ExprKind::Assign { value, .. } = &mut update_expr.kind else {
        unreachable!();
    };
    value.ty = int_ty;
    let ExprKind::Binary { lhs, rhs, .. } = &mut value.kind else {
        unreachable!();
    };
    lhs.ty = int_ty;
    rhs.ty = int_ty;
    cond.ty = Ty::Boolean;
    // A counter that starts at or above zero and only counts up is a valid
    // array index as it stands, so a read of it that feeds `numberToIndex` can
    // hand over the integer instead of going round through `f64`. See
    // `wrap_expr`. A counter that can be negative must not: `a[-1]` is a
    // named property lookup in JS, and `numberToIndex` is what says so.
    let indexes_directly = start >= 0 && step > 0;
    wrap_reads(body, slot, int_ty, indexes_directly);
    cx.locals[slot as usize] = int_ty;
    cx.promoted.insert(slot, counter_max);
    Ok(())
}

/// Wrap every read of `slot` below `stmts` in a `Convert` back to `f64`.
fn wrap_reads(stmts: &mut [Stmt], slot: LocalSlot, int_ty: Ty, indexes_directly: bool) {
    for s in stmts {
        let mut exprs = Vec::new();
        let mut children = Vec::new();
        parts(s, &mut exprs, &mut children);
        for e in exprs {
            wrap_expr(e, slot, int_ty, indexes_directly);
        }
        for c in children {
            wrap_reads(std::slice::from_mut(c), slot, int_ty, indexes_directly);
        }
    }
}

/// Whether `expr` is `numberToIndex(Local(slot))` as the checker emitted it
/// for `a[i]`, before this pass retyped the counter.
///
/// Promotion without this check makes array indexing **slower**, not faster:
/// the checker already wrapped the read in `numberToIndex` while the counter
/// was `f64`, so the promoted read goes integer -> `Convert` -> `f64` ->
/// saturating convert -> back -> integrality compare -> integer. Measured on
/// `bench/read_for.ts` against `bench/read.ts` (30,000,000 reads, each in its
/// own process): the promoted `for` loop ran 181 ms against the unpromoted
/// `while` loop's 148, and against 113 for a counter declared `int`, which
/// needs no conversion at all. Peeling both sides off is what makes promotion
/// pay here.
fn is_index_of(expr: &Expr, slot: LocalSlot) -> bool {
    let ExprKind::CallBuiltin { id, args } = &expr.kind else {
        return false;
    };
    let Some((number_to_index, _)) = zun_natives::resolve("typedArrayAny", "numberToIndex") else {
        return false;
    };
    *id == number_to_index
        && matches!(args.as_slice(), [arg] if matches!(arg.kind, ExprKind::Local(s) if s == slot))
}

fn wrap_expr(expr: &mut Expr, slot: LocalSlot, int_ty: Ty, indexes_directly: bool) {
    if indexes_directly && is_index_of(expr, slot) {
        // The counter is already the index this call would compute.
        let span = expr.span;
        *expr = Expr {
            kind: ExprKind::Local(slot),
            ty: int_ty,
            span,
        };
        return;
    }
    if matches!(expr.kind, ExprKind::Local(s) if s == slot) {
        let span = expr.span;
        let read = Expr {
            kind: ExprKind::Local(slot),
            ty: int_ty,
            span,
        };
        *expr = Expr {
            kind: ExprKind::Convert {
                value: Box::new(read),
            },
            ty: Ty::F64,
            span,
        };
        return;
    }
    for child in expr_children(expr) {
        wrap_expr(child, slot, int_ty, indexes_directly);
    }
}

/// The expressions and nested statements directly owned by `stmt`.
pub(crate) fn parts<'a>(stmt: &'a mut Stmt, exprs: &mut Vec<&'a mut Expr>, stmts: &mut Vec<&'a mut Stmt>) {
    match stmt {
        Stmt::Let { init, .. } | Stmt::BoxedLet { init, .. } => exprs.push(init),
        Stmt::Group(body) => stmts.extend(body.iter_mut()),
        Stmt::Expr(e) | Stmt::Throw(e) => exprs.push(e),
        Stmt::If {
            cond,
            then_body,
            else_body,
        } => {
            exprs.push(cond);
            stmts.extend(then_body.iter_mut());
            stmts.extend(else_body.iter_mut());
        }
        Stmt::While { cond, body } | Stmt::DoWhile { body, cond } => {
            exprs.push(cond);
            stmts.extend(body.iter_mut());
        }
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            if let Some(init) = init {
                stmts.push(init);
            }
            exprs.push(cond);
            if let Some(update) = update {
                exprs.push(update);
            }
            stmts.extend(body.iter_mut());
        }
        Stmt::ForOf {
            iterator,
            done,
            next,
            body,
            ..
        } => {
            exprs.push(iterator);
            exprs.push(done);
            exprs.push(next);
            stmts.extend(body.iter_mut());
        }
        Stmt::Labeled { body, .. } => stmts.push(body),
        Stmt::Break(_) | Stmt::Continue(_) => {}
        Stmt::Return(e) => exprs.extend(e.iter_mut()),
        Stmt::Try {
            body,
            catches,
            finally_body,
        } => {
            stmts.extend(body.iter_mut());
            for c in catches {
                stmts.extend(c.body.iter_mut());
            }
            if let Some(f) = finally_body {
                stmts.extend(f.iter_mut());
            }
        }
    }
}

/// The sub-expressions directly owned by `expr`.
pub(crate) fn expr_children(expr: &mut Expr) -> Vec<&mut Expr> {
    use ExprKind::*;
    let mut out: Vec<&mut Expr> = Vec::new();
    match &mut expr.kind {
        Number(_) | String(_) | Boolean(_) | Null | Local(_) | CellLoad { .. }
        | CellRef { .. } | CaptureRef { .. } | FunctionRef { .. } | SelfClosure
        | CaptureLoad { .. } | DynamicNew | RealmGlobal | StaticFieldGet { .. } | Error => {}
        CellStore { value, .. }
        | CaptureStore { value, .. }
        | Assign { value, .. }
        | Await { operand: value }
        | ImportDynamic { specifier: value }
        | Yield { value }
        | BoxAny { value }
        | CellNew { value }
        | Convert { value }
        | StaticFieldSet { value, .. }
        | Unary { operand: value, .. }
        | ArrayLength { object: value }
        | ArrayPop { object: value }
        | ArrayNew { length: value }
        | DynamicGet { object: value, .. }
        | OptionalDynamicGet { object: value, .. }
        | FieldGet { object: value, .. } => out.push(value),
        Closure { captures, .. } => out.extend(captures.iter_mut().map(|c| &mut *c.value)),
        Binary { lhs, rhs, .. } => {
            out.push(lhs);
            out.push(rhs);
        }
        Conditional {
            condition,
            when_true,
            when_false,
        } => {
            out.push(condition);
            out.push(when_true);
            out.push(when_false);
        }
        Call { args, .. }
        | CallRest { args, .. }
        | GeneratorCall { args, .. }
        | CallBuiltin { args, .. }
        | OptionalCallBuiltin { args, .. }
        | RegexMatch { args, .. }
        | ExternalCall { args, .. }
        | MethodCall { args, .. }
        | StaticCall { args, .. }
        | MethodCallRest { args, .. }
        | New { args, .. } => out.extend(args.iter_mut()),
        CallRestArray { args, .. } => out.push(args),
        CallRestArrayFixed { fixed_args, args, .. } => {
            out.extend(fixed_args.iter_mut());
            out.push(args);
        }
        FunctionBind { callee, args, .. }
        | IndirectCall { callee, args, .. }
        | IndirectCallRest { callee, args, .. }
        | OptionalIndirectCall { callee, args, .. } => {
            out.push(callee);
            out.extend(args.iter_mut());
        }
        Sequence { effect, value } => {
            out.push(effect);
            out.push(value);
        }
        DynamicGetValue { object, key } | OptionalDynamicGetValue { object, key } => {
            out.push(object);
            out.push(key);
        }
        DynamicSet { object, value, .. } | FieldSet { object, value, .. } => {
            out.push(object);
            out.push(value);
        }
        DynamicSetValue { object, key, value } | ArraySet { object, index: key, value } => {
            out.push(object);
            out.push(key);
            out.push(value);
        }
        DynamicObjectLiteral { entries } => {
            for entry in entries {
                match entry {
                    ObjectEntry::Data { key, value } => {
                        if let ObjectKey::Computed(k) = key {
                            out.push(k);
                        }
                        out.push(value);
                    }
                    ObjectEntry::Install { args, .. } => out.extend(args.iter_mut()),
                }
            }
        }
        MethodCallRestArray { receiver, args, .. } => {
            out.push(receiver);
            out.push(args);
        }
        MethodCallRestArrayFixed {
            receiver,
            fixed_args,
            args,
            ..
        } => {
            out.push(receiver);
            out.extend(fixed_args.iter_mut());
            out.push(args);
        }
        NewWithConstructor { defaults, args, .. } => {
            out.extend(defaults.iter_mut());
            out.extend(args.iter_mut());
        }
        ArrayLiteral { elements } => out.extend(elements.iter_mut().flatten()),
        ArraySpreadLiteral { parts } => {
            for part in parts {
                match part {
                    ArrayPart::Element(e) => out.push(e),
                    ArrayPart::Hole => {}
                    ArrayPart::Spread { source, .. } => out.push(source),
                }
            }
        }
        ArrayGet { object, index } => {
            out.push(object);
            out.push(index);
        }
        ArrayPush { object, value } => {
            out.push(object);
            out.push(value);
        }
    }
    out
}
