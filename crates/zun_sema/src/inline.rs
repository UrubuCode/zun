//! Tiny free-function inlining at the HIR level.
//!
//! CoreCLR splits the inline decision in two: a callee at or below
//! `ALWAYS_INLINE_SIZE` (16 IL bytes) is a candidate on size alone, with no
//! profitability model (`inlinepolicy.cpp`). Only that first tier is built here.
//!
//! Doing it in HIR (the compiler owns the IL producer, so there is no reason to
//! wait for the JIT) means Tier 0 stops paying frame setup too, both tiers run
//! the same instructions, and the result is visible in `zun disasm`.
//!
//! A call `f(a0, a1, ..)` is replaced by `f`'s returned expression with each
//! parameter read substituted by the matching argument. That is plain
//! expression substitution, which is only sound because of two restrictions:
//!
//! * every argument is a literal or a local read, so duplicating or reordering
//!   it can neither repeat a side effect nor change evaluation order;
//! * the callee expression is drawn from a whitelist with no calls and no
//!   writes, so nothing between the call point and the argument reads can
//!   modify the argument's local.
//!
//! # Widening: ordered-once arguments and nested rounds
//!
//! Two extensions sit behind one switch (`ZUN_NO_EXTRA_INLINE=1` restores the
//! behaviour described above exactly, read once per compilation):
//!
//! 1. **Non-trivial arguments.** An argument that is not a literal or a local
//!    read (a call, a property read, arithmetic, ...) is accepted when the
//!    inlined program evaluates it exactly once, in the same order relative to
//!    every other argument. That holds when the callee body is *total* (it
//!    cannot throw, so no operation of the body can slip between two argument
//!    evaluations) and every non-literal parameter is read exactly once, outside
//!    any `&&`/`||`/`??`/`?:` branch, in parameter order. A parameter the body
//!    never reads keeps its effect by riding on the next used argument as a
//!    `Sequence`; a trailing unused effectful argument is refused (nothing after
//!    it could carry the effect). Literal arguments may be read any number of
//!    times in any order: they have no effect.
//! 2. **Nested rounds.** A callee that only called other tiny functions becomes
//!    call-free once those calls are inlined, so templates are recomputed for
//!    up to [`MAX_ROUNDS`] rounds. Recursion, direct or mutual, never produces a
//!    call-free body, so it never becomes a template and the loop terminates.
//!
//! Size bound: a template is at most [`MAX_NODES`] nodes *after* its own calls
//! were inlined, and a call site gains one copy of it plus each argument once
//! (a literal at most [`MAX_NODES`] times), so growth per site is bounded by a
//! constant and nothing compounds across rounds.
//!
//! Frames: the callee never calls and, when it may be given a non-trivial
//! argument, never throws, so it can appear on no stack trace; an argument is
//! evaluated in the caller's frame before and after inlining alike, so
//! `Error.stack` and the sequence-point line are unchanged.
//!
//! Prove-or-bail like [`crate::loop_counters`]: every rejected call site
//! records an [`InlineBail`]. The inlined callee stays in the program.

use std::collections::HashSet;

use crate::hir::{BinaryOp, Expr, ExprKind, FuncIndex, Function, Program, Stmt, UnaryOp};
use crate::loop_counters::{expr_children, parts};

/// Largest returned-expression node count (echoes `ALWAYS_INLINE_SIZE`).
const MAX_NODES: usize = 16;

/// Most template-recomputation rounds (see the module docs).
const MAX_ROUNDS: usize = 3;

/// Why a call site was not inlined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum InlineBail {
    /// The callee is a class member (method, constructor, accessor).
    Member,
    /// The callee is async, a generator, has a rest parameter or a default.
    UnsupportedSignature,
    /// The callee body is not exactly one `return <expr>;` (this includes a
    /// bodyless declaration).
    NotSingleReturn,
    /// The call site does not pass exactly `param_count` arguments.
    ArityMismatch,
    /// An argument is not a literal or a local read, or its type differs from
    /// the parameter's.
    ArgumentNotSimple,
    /// The returned expression contains a call of some kind.
    ContainsCall,
    /// The returned expression reads a captured cell, the environment, ...
    Captured,
    /// The returned expression reads a local other than a parameter.
    ForeignLocal,
    /// The returned expression uses a node outside the pure whitelist.
    UnsupportedNode,
    /// The returned expression has more than [`MAX_NODES`] nodes.
    TooLarge,
    /// The returned expression's type differs from the call's.
    TypeMismatch,
    /// A non-trivial argument was passed to a callee that may throw, so the
    /// body could run between two argument evaluations.
    NotTotal,
    /// A non-trivial argument is read zero times (with nothing after it to carry
    /// its effect), more than once, conditionally, or out of parameter order.
    ArgumentOrder,
    /// The callee declares a hidden `this` parameter (its name ends in `@this`).
    DeclaresThis,
}

/// The outcome of running the pass over a program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InlineReport {
    /// Number of call sites replaced.
    pub inlined: usize,
    /// Every rejected call site, by reason.
    pub bails: Vec<InlineBail>,
}

/// One read of a parameter in the callee body, in evaluation order.
#[derive(Debug, Clone, Copy)]
struct ParamRead {
    slot: usize,
    /// Under a `&&`/`||`/`??` right operand or a `?:` branch.
    conditional: bool,
}

/// A callee that passed every callee-side rule.
struct Template {
    param_count: usize,
    locals: Vec<crate::hir::Ty>,
    body: Expr,
    /// Parameter reads in evaluation order.
    reads: Vec<ParamRead>,
    /// The body cannot throw: only arithmetic, comparison and logic on `f64`
    /// or `boolean` operands, literals and parameter reads.
    total: bool,
}

/// What the pass may do, fixed once per compilation.
#[derive(Clone, Copy)]
struct Config {
    /// Ordered-once arguments and nested rounds; off by `ZUN_NO_EXTRA_INLINE`.
    extra: bool,
    /// A callee may return a plain-data object literal. Only [`LiteralCallees`]
    /// sets this: expanding such a call is worth it only when
    /// [`crate::scalar_literals`] proves the object local, because an
    /// allocation inlined into a loop that is not removed would pin the loop to
    /// Tier 0 (`NewDynamic` is not lowered) where the call kept it native.
    literals: bool,
}

type Templates = Vec<Result<Template, InlineBail>>;

/// Inline tiny free-function calls in every function and closure body.
pub fn inline_tiny_calls(program: &mut Program) -> InlineReport {
    // Debugging and A/B switches: `ZUN_NO_INLINE=1` leaves every call as
    // written; `ZUN_NO_EXTRA_INLINE=1` keeps only the original rules.
    if std::env::var_os("ZUN_NO_INLINE").is_some() {
        return InlineReport::default();
    }
    let config = Config {
        extra: std::env::var_os("ZUN_NO_EXTRA_INLINE").is_none(),
        literals: false,
    };
    let report = inline_with(program, config);
    if std::env::var_os("ZUN_INLINE_TRACE").is_some() {
        eprintln!(
            "inline: {} call site(s) inlined, {} refused {:?}",
            report.inlined,
            report.bails.len(),
            report.bails,
        );
    }
    report
}

fn inline_with(program: &mut Program, config: Config) -> InlineReport {
    let mut total = InlineReport::default();
    let rounds = if config.extra { MAX_ROUNDS } else { 1 };
    let members: HashSet<FuncIndex> = program
        .classes
        .iter()
        .flat_map(|c| c.methods.iter().copied())
        .collect();
    for _ in 0..rounds {
        let mut report = InlineReport::default();
        // Callee templates are computed up front and contain no calls, so
        // inlining into one function never changes another's template within a
        // round.
        let templates: Templates = program
            .functions
            .iter()
            .enumerate()
            .map(|(i, f)| template(i as FuncIndex, f, &members, config))
            .collect();
        for function in &mut program.functions {
            if function.is_async || function.is_generator {
                continue;
            }
            inline_stmts(&mut function.body, &templates, config, &mut report);
        }
        for closure in &mut program.closures {
            if closure.is_async || closure.is_generator {
                continue;
            }
            inline_stmts(&mut closure.body, &templates, config, &mut report);
        }
        total.inlined += report.inlined;
        // Only the last round's refusals describe the final program.
        total.bails = report.bails;
        if report.inlined == 0 {
            break;
        }
    }
    total
}

fn template(
    index: FuncIndex,
    f: &Function,
    members: &HashSet<FuncIndex>,
    config: Config,
) -> Result<Template, InlineBail> {
    if members.contains(&index) && reads_receiver(f) {
        return Err(InlineBail::Member);
    }
    if f.is_async
        || f.is_generator
        || f.rest_param.is_some()
        || f.defaults.iter().any(Option::is_some)
    {
        return Err(InlineBail::UnsupportedSignature);
    }
    if config.extra && f.name.ends_with("@this") {
        return Err(InlineBail::DeclaresThis);
    }
    let [Stmt::Return(Some(body))] = f.body.as_slice() else {
        return Err(InlineBail::NotSingleReturn);
    };
    let param_count = f.param_count as usize;
    let mut scan = Scan {
        literals: config.literals,
        ..Scan::default()
    };
    check_node(body, param_count, false, &mut scan)?;
    if scan.nodes > MAX_NODES {
        return Err(InlineBail::TooLarge);
    }
    Ok(Template {
        param_count,
        locals: f.locals.clone(),
        body: body.clone(),
        reads: scan.reads,
        total: !scan.may_throw,
    })
}

/// Facts gathered by the whitelist walk.
#[derive(Default)]
struct Scan {
    nodes: usize,
    reads: Vec<ParamRead>,
    may_throw: bool,
    /// Plain-data object literals are admitted (see [`Config::literals`]).
    literals: bool,
}

fn is_float(ty: &crate::hir::Ty) -> bool {
    matches!(ty, crate::hir::Ty::Float(_))
}

/// Whether `op` over operands typed `lhs`/`rhs` cannot throw. Deliberately
/// narrow: `f64`/`boolean` only, so no coercion, no integer trap, no BigInt.
fn total_binary(op: BinaryOp, lhs: &crate::hir::Ty, rhs: &crate::hir::Ty) -> bool {
    use BinaryOp::*;
    use crate::hir::Ty::Boolean;
    match op {
        Add | Sub | Mul | Div | Rem | Pow | Lt | Le | Gt | Ge | Eq | Ne => {
            is_float(lhs) && is_float(rhs)
        }
        And | Or => *lhs == Boolean && *rhs == Boolean,
        _ => false,
    }
}

/// Whitelist walk: pure nodes only, parameters as the only locals.
fn check_node(
    e: &Expr,
    param_count: usize,
    conditional: bool,
    scan: &mut Scan,
) -> Result<(), InlineBail> {
    use ExprKind::*;
    scan.nodes += 1;
    match &e.kind {
        Number(_) | String(_) | Boolean(_) | Null => {}
        Local(slot) => {
            if *slot as usize >= param_count {
                return Err(InlineBail::ForeignLocal);
            }
            scan.reads.push(ParamRead {
                slot: *slot as usize,
                conditional,
            });
        }
        Unary { op, operand } => {
            check_node(operand, param_count, conditional, scan)?;
            let total = matches!(op, UnaryOp::Neg) && is_float(&operand.ty)
                || matches!(op, UnaryOp::Not) && operand.ty == crate::hir::Ty::Boolean;
            scan.may_throw |= !total;
        }
        // A plain-data literal whose values are themselves whitelisted. Building
        // it allocates and nothing else: it has no getter, spread or computed
        // key to run user code, so it cannot throw, and each call site gets its
        // own fresh object exactly as the call did.
        DynamicObjectLiteral { entries } if scan.literals => {
            let mut seen: Vec<&str> = Vec::new();
            for entry in entries {
                let crate::hir::ObjectEntry::Data {
                    key: crate::hir::ObjectKey::Named(name),
                    value,
                } = entry
                else {
                    return Err(InlineBail::UnsupportedNode);
                };
                if name == "__proto__" || seen.contains(&name.as_str()) {
                    return Err(InlineBail::UnsupportedNode);
                }
                seen.push(name);
                check_node(value, param_count, conditional, scan)?;
            }
        }
        BoxAny { value: inner } if scan.literals => {
            check_node(inner, param_count, conditional, scan)?;
        }
        Convert { value: operand } | ArrayLength { object: operand } => {
            check_node(operand, param_count, conditional, scan)?;
            scan.may_throw = true;
        }
        Binary { op, lhs, rhs } => {
            check_node(lhs, param_count, conditional, scan)?;
            let short_circuit = matches!(op, BinaryOp::And | BinaryOp::Or | BinaryOp::Nullish);
            check_node(rhs, param_count, conditional || short_circuit, scan)?;
            scan.may_throw |= !total_binary(*op, &lhs.ty, &rhs.ty);
        }
        Conditional {
            condition,
            when_true,
            when_false,
        } => {
            check_node(condition, param_count, conditional, scan)?;
            check_node(when_true, param_count, true, scan)?;
            check_node(when_false, param_count, true, scan)?;
            scan.may_throw |= condition.ty != crate::hir::Ty::Boolean;
        }
        Call { .. }
        | CallRest { .. }
        | GeneratorCall { .. }
        | CallBuiltin { .. }
        | OptionalCallBuiltin { .. }
        | RegexMatch { .. }
        | ExternalCall { .. }
        | MethodCall { .. }
        | StaticCall { .. }
        | MethodCallRest { .. }
        | CallRestArray { .. }
        | CallRestArrayFixed { .. }
        | MethodCallRestArray { .. }
        | MethodCallRestArrayFixed { .. }
        | IndirectCall { .. }
        | IndirectCallRest { .. }
        | OptionalIndirectCall { .. }
        | FunctionBind { .. }
        | New { .. }
        | NewWithConstructor { .. } => return Err(InlineBail::ContainsCall),
        CellLoad { .. }
        | CellRef { .. }
        | CellStore { .. }
        | CaptureRef { .. }
        | CaptureLoad { .. }
        | CaptureStore { .. }
        | SelfClosure
        | Closure { .. } => return Err(InlineBail::Captured),
        _ => return Err(InlineBail::UnsupportedNode),
    }
    Ok(())
}

fn inline_stmts(stmts: &mut [Stmt], templates: &Templates, config: Config, r: &mut InlineReport) {
    for s in stmts {
        let mut exprs = Vec::new();
        let mut children = Vec::new();
        parts(s, &mut exprs, &mut children);
        for e in exprs {
            inline_expr(e, templates, config, r);
        }
        for c in children {
            inline_stmts(std::slice::from_mut(c), templates, config, r);
        }
    }
}

/// Post-order: arguments are rewritten before the call that owns them.
fn inline_expr(expr: &mut Expr, templates: &Templates, config: Config, r: &mut InlineReport) {
    for child in expr_children(expr) {
        inline_expr(child, templates, config, r);
    }
    // A `StaticCall` is here because `devirtualize` named one body at what the
    // source wrote as a virtual call. It is as inlinable as a `Call`; whether
    // the body can stand without its receiver was decided in `template`.
    let (func, args) = match &expr.kind {
        ExprKind::Call { func, args } | ExprKind::StaticCall { func, args } => (*func, args),
        _ => return,
    };
    match try_inline(expr, func, args, templates, config) {
        Ok(replacement) => {
            *expr = replacement;
            r.inlined += 1;
        }
        Err(reason) => r.bails.push(reason),
    }
}

fn is_literal(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Boolean(_)
    )
}

fn is_simple_arg(e: &Expr) -> bool {
    is_literal(e) || matches!(e.kind, ExprKind::Local(_))
}

/// Whether a class member's body mentions its receiver.
///
/// A member is normally refused as a template, because the receiver is slot 0
/// and substituting it raises questions this inliner does not answer (the
/// receiver's own evaluation order, and a `this` that is not a plain local).
/// A member that never mentions slot 0 raises none of them: `area() { return
/// 2; }` is a function of nothing, and once
/// [`crate::devirtualize`] has named it at a call site there is no reason to
/// keep the call.
///
/// Deliberately coarse -- any mention of slot 0, read or otherwise, refuses --
/// because the cost of being wrong here is a miscompile and the cost of being
/// conservative is one missed inline.
fn reads_receiver(f: &Function) -> bool {
    fn walk(e: &mut Expr) -> bool {
        matches!(
            e.kind,
            ExprKind::Local(0)
                | ExprKind::CellLoad { slot: 0 }
                | ExprKind::CellRef { slot: 0 }
                | ExprKind::CellStore { slot: 0, .. }
                | ExprKind::Assign { slot: 0, .. }
        ) || expr_children(e).into_iter().any(walk)
    }
    // Any other shape is refused as a template anyway; say "yes" so this
    // function is never the reason one is accepted.
    let [Stmt::Return(Some(body))] = f.body.as_slice() else {
        return true;
    };
    walk(&mut body.clone())
}

fn try_inline(
    call: &Expr,
    func: FuncIndex,
    args: &[Expr],
    templates: &Templates,
    config: Config,
) -> Result<Expr, InlineBail> {
    let t = templates
        .get(func as usize)
        .ok_or(InlineBail::NotSingleReturn)?
        .as_ref()
        .map_err(|b| *b)?;
    if args.len() != t.param_count {
        return Err(InlineBail::ArityMismatch);
    }
    let complex = args.iter().any(|a| !is_simple_arg(a));
    if complex && !config.extra {
        return Err(InlineBail::ArgumentNotSimple);
    }
    for (i, a) in args.iter().enumerate() {
        // A parameter the body never reads is substituted nowhere, so its
        // declared type cannot reach the result. This is what lets a
        // devirtualised member inline: the receiver's slot is typed with the
        // exact class, while the argument carries the local's declared base
        // type, and the two will not match even though the body ignores both.
        if !t.reads.iter().any(|r| r.slot == i) {
            continue;
        }
        if t.locals.get(i) != Some(&a.ty) {
            return Err(InlineBail::ArgumentNotSimple);
        }
    }
    // A callee whose inferred return type is `any` returns a literal typed
    // `DynamicObject`; the two are one representation and `ret` emits no
    // conversion, so the call-site expression is that literal retyped.
    let retyped = config.literals
        && t.body.ty == crate::hir::Ty::DynamicObject
        && call.ty == crate::hir::Ty::Any;
    if t.body.ty != call.ty && !retyped {
        return Err(InlineBail::TypeMismatch);
    }
    let fix = |mut e: Expr| {
        if retyped {
            e.ty = call.ty.clone();
        }
        e
    };
    if !complex {
        let mut out = t.body.clone();
        let mut slots: Vec<Slot> = args.iter().map(|a| Slot::Shared(a.clone())).collect();
        substitute(&mut out, &mut slots);
        return Ok(fix(out));
    }
    if let Some(mut slots) = effect_free(t, args) {
        let mut out = t.body.clone();
        substitute(&mut out, &mut slots);
        return Ok(fix(out));
    }
    let mut slots = ordered_once(t, args)?;
    let mut out = t.body.clone();
    substitute(&mut out, &mut slots);
    Ok(fix(out))
}

/// The replacement for one parameter.
enum Slot {
    /// Cloned at every read: a literal, or a local read when nothing can write
    /// between the call point and the read.
    Shared(Expr),
    /// Moved into its single read.
    Once(Option<Expr>),
    /// Never read and free of effects.
    Dropped,
}

/// Extra nodes one inlined call may add by duplicating effect-free arguments.
const MAX_DUPLICATED_NODES: usize = 8;

/// Node count of `e` when it is built only from literals, local reads and
/// arithmetic that cannot throw; `None` otherwise. Evaluating such an expression
/// has no effect and no outcome other than its value, so it may be repeated,
/// reordered and dropped.
fn effect_free_nodes(e: &Expr) -> Option<usize> {
    match &e.kind {
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Boolean(_) | ExprKind::Local(_) => {
            Some(1)
        }
        ExprKind::Unary { op, operand } => {
            let total = matches!(op, UnaryOp::Neg) && is_float(&operand.ty)
                || matches!(op, UnaryOp::Not) && operand.ty == crate::hir::Ty::Boolean;
            if total {
                effect_free_nodes(operand).map(|n| n + 1)
            } else {
                None
            }
        }
        ExprKind::Binary { op, lhs, rhs } if total_binary(*op, &lhs.ty, &rhs.ty) => {
            Some(effect_free_nodes(lhs)? + effect_free_nodes(rhs)? + 1)
        }
        _ => None,
    }
}

/// When every argument is effect-free, substitute them by copy: reads may repeat
/// because nothing between the call point and a read can change a local (the
/// body has no writes or calls and the arguments have none either), and the
/// duplication is capped by [`MAX_DUPLICATED_NODES`].
fn effect_free(t: &Template, args: &[Expr]) -> Option<Vec<Slot>> {
    let mut extra = 0usize;
    for (i, a) in args.iter().enumerate() {
        let nodes = effect_free_nodes(a)?;
        let reads = t.reads.iter().filter(|r| r.slot == i).count();
        extra += nodes.saturating_sub(1) * reads.saturating_sub(1);
    }
    (extra <= MAX_DUPLICATED_NODES).then(|| args.iter().map(|a| Slot::Shared(a.clone())).collect())
}

/// Prove the ordered-once conditions (see the module docs) or say which fails.
fn ordered_once(t: &Template, args: &[Expr]) -> Result<Vec<Slot>, InlineBail> {
    if !t.total {
        return Err(InlineBail::NotTotal);
    }
    let mut counts = vec![0usize; args.len()];
    let mut last_non_literal: Option<usize> = None;
    for read in &t.reads {
        counts[read.slot] += 1;
        if is_literal(&args[read.slot]) {
            continue;
        }
        if read.conditional || last_non_literal.is_some_and(|prev| prev >= read.slot) {
            return Err(InlineBail::ArgumentOrder);
        }
        last_non_literal = Some(read.slot);
    }
    let mut slots = Vec::with_capacity(args.len());
    // Effects of unread complex arguments, waiting for the next read to ride on.
    let mut pending: Vec<Expr> = Vec::new();
    for (i, a) in args.iter().enumerate() {
        if is_literal(a) {
            slots.push(Slot::Shared(a.clone()));
            continue;
        }
        match counts[i] {
            0 if matches!(a.kind, ExprKind::Local(_)) => slots.push(Slot::Dropped),
            0 => {
                pending.push(a.clone());
                slots.push(Slot::Dropped);
            }
            1 => {
                let mut value = a.clone();
                // The earliest pending effect must run first, so wrap inside out.
                for effect in pending.drain(..).rev() {
                    let ty = value.ty.clone();
                    let span = value.span;
                    value = Expr {
                        kind: ExprKind::Sequence {
                            effect: Box::new(effect),
                            value: Box::new(value),
                        },
                        ty,
                        span,
                    };
                }
                slots.push(Slot::Once(Some(value)));
            }
            _ => return Err(InlineBail::ArgumentOrder),
        }
    }
    if !pending.is_empty() {
        return Err(InlineBail::ArgumentOrder);
    }
    Ok(slots)
}

fn substitute(expr: &mut Expr, slots: &mut [Slot]) {
    if let ExprKind::Local(slot) = expr.kind {
        // Checked in `check_node`: only parameters are read.
        match &mut slots[slot as usize] {
            Slot::Shared(arg) => *expr = arg.clone(),
            Slot::Once(arg) => *expr = arg.take().expect("proved read exactly once"),
            Slot::Dropped => unreachable!("a dropped parameter has no read"),
        }
        return;
    }
    for child in expr_children(expr) {
        substitute(child, slots);
    }
}

/// The callees whose returned expression is a plain-data object literal, for
/// [`crate::scalar_literals`]: it asks to expand one call at a time, and only
/// after it has proved the binding of the result never escapes.
pub struct LiteralCallees {
    templates: Templates,
    config: Config,
}

/// Collect the literal-returning callees of `program` (as it stands now).
pub fn literal_callees(program: &Program) -> LiteralCallees {
    let config = Config {
        extra: true,
        literals: true,
    };
    let members: HashSet<FuncIndex> = program
        .classes
        .iter()
        .flat_map(|c| c.methods.iter().copied())
        .collect();
    let templates = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| template(i as FuncIndex, f, &members, config))
        .collect();
    LiteralCallees { templates, config }
}

impl LiteralCallees {
    /// The object literal `call` evaluates to, when `call` is a call of a
    /// literal-returning callee that the inliner's own argument rules accept.
    pub fn expand(&self, call: &Expr) -> Option<Expr> {
        let ExprKind::Call { func, args } = &call.kind else {
            return None;
        };
        let template = self.templates.get(*func as usize)?.as_ref().ok()?;
        if !matches!(template.body.kind, ExprKind::DynamicObjectLiteral { .. }) {
            return None;
        }
        try_inline(call, *func, args, &self.templates, self.config).ok()
    }
}
