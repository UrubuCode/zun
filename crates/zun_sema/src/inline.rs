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
//! Prove-or-bail like [`crate::loop_counters`]: every rejected call site
//! records an [`InlineBail`]. The inlined callee stays in the program.

use std::collections::HashSet;

use crate::hir::{Expr, ExprKind, FuncIndex, Function, Program, Stmt};
use crate::loop_counters::{expr_children, parts};

/// Largest returned-expression node count (echoes `ALWAYS_INLINE_SIZE`).
const MAX_NODES: usize = 16;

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
}

/// The outcome of running the pass over a program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InlineReport {
    /// Number of call sites replaced.
    pub inlined: usize,
    /// Every rejected call site, by reason.
    pub bails: Vec<InlineBail>,
}

/// A callee that passed every callee-side rule.
struct Template {
    param_count: usize,
    locals: Vec<crate::hir::Ty>,
    body: Expr,
}

/// Inline tiny free-function calls in every function and closure body.
pub fn inline_tiny_calls(program: &mut Program) -> InlineReport {
    let mut report = InlineReport::default();
    // Debugging and A/B switch: `ZUN_NO_INLINE=1` leaves every call as written.
    if std::env::var_os("ZUN_NO_INLINE").is_some() {
        return report;
    }
    let members: HashSet<FuncIndex> = program
        .classes
        .iter()
        .flat_map(|c| c.methods.iter().copied())
        .collect();
    // Callee templates are computed up front. They contain no calls, so
    // inlining into one function never changes another's template.
    let templates: Vec<Result<Template, InlineBail>> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| template(i as FuncIndex, f, &members))
        .collect();
    for function in &mut program.functions {
        if function.is_async || function.is_generator {
            continue;
        }
        inline_stmts(&mut function.body, &templates, &mut report);
    }
    for closure in &mut program.closures {
        if closure.is_async || closure.is_generator {
            continue;
        }
        inline_stmts(&mut closure.body, &templates, &mut report);
    }
    report
}

fn template(
    index: FuncIndex,
    f: &Function,
    members: &HashSet<FuncIndex>,
) -> Result<Template, InlineBail> {
    if members.contains(&index) {
        return Err(InlineBail::Member);
    }
    if f.is_async
        || f.is_generator
        || f.rest_param.is_some()
        || f.defaults.iter().any(Option::is_some)
    {
        return Err(InlineBail::UnsupportedSignature);
    }
    let [Stmt::Return(Some(body))] = f.body.as_slice() else {
        return Err(InlineBail::NotSingleReturn);
    };
    let param_count = f.param_count as usize;
    let mut nodes = 0;
    check_node(body, param_count, &mut nodes)?;
    if nodes > MAX_NODES {
        return Err(InlineBail::TooLarge);
    }
    Ok(Template {
        param_count,
        locals: f.locals.clone(),
        body: body.clone(),
    })
}

/// Whitelist walk: pure nodes only, parameters as the only locals.
fn check_node(e: &Expr, param_count: usize, nodes: &mut usize) -> Result<(), InlineBail> {
    use ExprKind::*;
    *nodes += 1;
    match &e.kind {
        Number(_) | String(_) | Boolean(_) | Null => {}
        Local(slot) => {
            if *slot as usize >= param_count {
                return Err(InlineBail::ForeignLocal);
            }
        }
        Unary { operand, .. } | Convert { value: operand } | ArrayLength { object: operand } => {
            check_node(operand, param_count, nodes)?
        }
        Binary { lhs, rhs, .. } => {
            check_node(lhs, param_count, nodes)?;
            check_node(rhs, param_count, nodes)?;
        }
        Conditional {
            condition,
            when_true,
            when_false,
        } => {
            check_node(condition, param_count, nodes)?;
            check_node(when_true, param_count, nodes)?;
            check_node(when_false, param_count, nodes)?;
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

fn inline_stmts(stmts: &mut [Stmt], templates: &[Result<Template, InlineBail>], r: &mut InlineReport) {
    for s in stmts {
        let mut exprs = Vec::new();
        let mut children = Vec::new();
        parts(s, &mut exprs, &mut children);
        for e in exprs {
            inline_expr(e, templates, r);
        }
        for c in children {
            inline_stmts(std::slice::from_mut(c), templates, r);
        }
    }
}

/// Post-order: arguments are rewritten before the call that owns them.
fn inline_expr(expr: &mut Expr, templates: &[Result<Template, InlineBail>], r: &mut InlineReport) {
    for child in expr_children(expr) {
        inline_expr(child, templates, r);
    }
    let ExprKind::Call { func, args } = &expr.kind else {
        return;
    };
    match try_inline(expr, *func, args, templates) {
        Ok(replacement) => {
            *expr = replacement;
            r.inlined += 1;
        }
        Err(reason) => r.bails.push(reason),
    }
}

fn is_simple_arg(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Boolean(_) | ExprKind::Local(_)
    )
}

fn try_inline(
    call: &Expr,
    func: FuncIndex,
    args: &[Expr],
    templates: &[Result<Template, InlineBail>],
) -> Result<Expr, InlineBail> {
    let t = templates
        .get(func as usize)
        .ok_or(InlineBail::NotSingleReturn)?
        .as_ref()
        .map_err(|b| *b)?;
    if args.len() != t.param_count {
        return Err(InlineBail::ArityMismatch);
    }
    for (i, a) in args.iter().enumerate() {
        if !is_simple_arg(a) || t.locals.get(i) != Some(&a.ty) {
            return Err(InlineBail::ArgumentNotSimple);
        }
    }
    if t.body.ty != call.ty {
        return Err(InlineBail::TypeMismatch);
    }
    let mut out = t.body.clone();
    substitute(&mut out, args);
    Ok(out)
}

fn substitute(expr: &mut Expr, args: &[Expr]) {
    if let ExprKind::Local(slot) = expr.kind {
        // Checked in `check_node`: only parameters are read.
        *expr = args[slot as usize].clone();
        return;
    }
    for child in expr_children(expr) {
        substitute(child, args);
    }
}
