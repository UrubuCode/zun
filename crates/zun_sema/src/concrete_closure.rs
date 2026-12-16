//! A call through a closure variable that provably holds one closure is a
//! *concrete* indirect call (`call.indirect` with the closure's method token).
//!
//! # The problem
//!
//! A closure expression is typed `Function(DYNAMIC_FUNCTION)`: the type carries
//! no callee identity, so `const f = (x) => x + 1; ... f(i)` lowers to a
//! `call.indirect` with the null token, and Tier 1 can only reach the callee
//! through the interpreter bridge. Tier 1 already lowers a call.indirect with a
//! concrete token to a guarded native `call` (`native_indirect.rs`), but no
//! ordinary TypeScript closure ever reached it. Two things stood in the way,
//! and this pass removes both:
//!
//! * the call's token was rid 0 -- it now names the closure;
//! * the local holding the closure was typed `Function(DYNAMIC)`, which ilgen
//!   stamps `JitKind::Other`, so `stloc` would have had to box a function value
//!   into an `any` (refused). The local is now typed with the closure's own
//!   index, which ilgen stamps `JitKind::Function` (see
//!   `zun_ilgen::helpers::is_concrete_function`), and Tier 1 keeps the closure's
//!   environment beside its rid in `fn_env_vars`.
//!
//! # The proof
//!
//! Prove-or-bail, in the spirit of [`crate::scalar_literals`]. A slot is
//! accepted only when **every** mention of it in the body is one of
//!
//! * the single `Stmt::Let` whose initialiser is a `Closure` expression, or
//! * the callee of a dynamic `IndirectCall` that is itself rewritten.
//!
//! Anything else -- a bare read (passing `f` on, returning it, storing it,
//! capturing it, comparing it), an assignment, a cell, a `for..of`/`catch`
//! binding -- is an escape or a possible second callee, and the slot keeps the
//! dynamic form. Requiring that no mention but the calls exists is stronger than
//! the "never reassigned" proof strictly needs, and deliberately so: a retyped
//! slot has `JitKind::Function`, which cannot be boxed or crossed through a
//! method boundary, so a slot whose value is observed elsewhere must not be
//! retyped at all.
//!
//! Each call is further required to be after the `Let` on every path that
//! reaches it (the walk keeps a scoped "bound" set), to pass exactly the
//! closure's parameter count with arguments of exactly the parameters' types (or
//! a scalar boxed into an `any` parameter), and the closure must be a plain
//! arrow-shaped function: not async, not a generator, no hidden `this`, no rest
//! parameter, a scalar/string/`any` return type.
//!
//! # What changes, and what does not
//!
//! The call node gets the closure's token and its real return type; the result
//! is wrapped in `BoxAny` to give back the `any` the surrounding expression was
//! checked against, so no consumer's type changes. The token is a monomorphism
//! assertion the interpreter enforces (a function value of another method
//! faults), and Tier 1's native path guards it the same way, so a wrong proof
//! can fault but never reach the wrong callee silently.
//!
//! Left alone on purpose: a self-recursive closure (its own name is a
//! `SelfClosure` binding, not a `Closure`), a closure in a field, an array or a
//! module-level binding, and a call from inside a nested closure.
//!
//! `ZUN_NO_CONCRETE_CLOSURE=1` leaves every call as written.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::hir::{
    closure_func_index, Expr, ExprKind, LocalSlot, Program, Stmt, Ty, DYNAMIC_FUNCTION,
};
use crate::loop_counters::{expr_children, parts};

/// Why a call through a closure variable kept the dynamic form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConcreteBail {
    /// The closure is async, a generator, takes `this`, or has a rest parameter.
    ClosureShape,
    /// The closure's return type is not a scalar, a string or `any`.
    ReturnType,
    /// The call's argument count differs from the closure's parameter count.
    Arity,
    /// An argument's type is not the parameter's type.
    ArgumentType,
    /// The call is not provably after the binding.
    NotBound,
}

/// The outcome of running the pass over a program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConcreteReport {
    /// Calls given a concrete callee.
    pub rewritten: usize,
    /// Slots retyped to their closure.
    pub retyped: usize,
    /// Every call through a single-closure local that was left dynamic.
    pub bails: Vec<ConcreteBail>,
}

/// Whether the pass is on. Read once per process.
pub fn concrete_closure_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ZUN_NO_CONCRETE_CLOSURE").is_none())
}

/// What the call site needs to know about one closure.
#[derive(Clone)]
struct Callee {
    params: Vec<Ty>,
    return_ty: Ty,
    shape_ok: bool,
}

/// Mentions of one candidate slot in a body.
#[derive(Default)]
struct Uses {
    /// `Stmt::Let` bindings of the slot.
    lets: usize,
    /// The closure the (first) `let` creates.
    closure: Option<u32>,
    /// Dynamic calls whose callee is exactly this slot.
    calls: usize,
    /// Any other mention: a read, a write, a cell, a capture.
    other: usize,
}

/// A type an argument or a result can have without any conversion beyond a
/// `box.any`: a machine scalar or a string.
fn scalar(ty: Ty) -> bool {
    matches!(ty, Ty::F64 | Ty::F32 | Ty::Boolean | Ty::String) || ty.is_int()
}

/// Make `any`-typed calls through single-closure locals concrete.
pub fn concretize_closure_calls(program: &mut Program) -> ConcreteReport {
    let mut report = ConcreteReport::default();
    if !concrete_closure_enabled() {
        return report;
    }
    let callees: Vec<Callee> = program
        .closures
        .iter()
        .map(|closure| {
            let count = closure.param_count as usize;
            // Local 0 is the hidden environment; the parameters follow it.
            let params: Vec<Ty> = closure.locals.iter().skip(1).take(count).copied().collect();
            Callee {
                shape_ok: !closure.is_async
                    && !closure.is_generator
                    && !closure.declares_this
                    && closure.rest_param.is_none()
                    && params.len() == count,
                params,
                return_ty: closure.return_ty,
            }
        })
        .collect();
    for function in &mut program.functions {
        if function.is_async || function.is_generator {
            continue;
        }
        run_body(&mut function.locals, &mut function.body, &callees, &mut report);
    }
    for closure in &mut program.closures {
        if closure.is_async || closure.is_generator {
            continue;
        }
        run_body(&mut closure.locals, &mut closure.body, &callees, &mut report);
    }
    report
}

fn run_body(
    locals: &mut [Ty],
    body: &mut [Stmt],
    callees: &[Callee],
    report: &mut ConcreteReport,
) {
    let mut uses: HashMap<LocalSlot, Uses> = HashMap::new();
    for stmt in body.iter_mut() {
        tally_stmt(stmt, &mut uses);
    }
    let singles: HashMap<LocalSlot, u32> = uses
        .iter()
        .filter(|(slot, u)| {
            u.lets == 1
                && u.other == 0
                && u.calls > 0
                && locals.get(**slot as usize) == Some(&Ty::Function(DYNAMIC_FUNCTION))
        })
        .filter_map(|(slot, u)| u.closure.map(|closure| (*slot, closure)))
        .collect();
    if singles.is_empty() {
        return;
    }
    let mut walk = Walk {
        singles: &singles,
        callees,
        rewritten: HashMap::new(),
        report,
    };
    let mut bound = HashSet::new();
    walk.stmts(body, &mut bound);
    // Retype only a slot whose every call was rewritten: a left-over dynamic
    // call would read a `Function`-kinded local with a null token.
    let rewritten = walk.rewritten;
    let mut slots: Vec<LocalSlot> = rewritten.keys().copied().collect();
    slots.sort_unstable();
    for slot in slots {
        if rewritten[&slot] == uses[&slot].calls {
            locals[slot as usize] = Ty::Function(closure_func_index(singles[&slot]));
            report.retyped += 1;
        }
    }
}

fn mark_other(uses: &mut HashMap<LocalSlot, Uses>, slot: LocalSlot) {
    uses.entry(slot).or_default().other += 1;
}

fn tally_stmt(stmt: &mut Stmt, uses: &mut HashMap<LocalSlot, Uses>) {
    match stmt {
        Stmt::Let { slot, init } => {
            let entry = uses.entry(*slot).or_default();
            entry.lets += 1;
            if entry.lets == 1 {
                entry.closure = match &init.kind {
                    ExprKind::Closure { function, .. }
                        if init.ty == Ty::Function(DYNAMIC_FUNCTION) =>
                    {
                        Some(*function)
                    }
                    _ => None,
                };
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
        tally_stmt(child, uses);
    }
}

fn tally_expr(expr: &mut Expr, uses: &mut HashMap<LocalSlot, Uses>) {
    match &mut expr.kind {
        // The one mention that is not an escape: the callee of a dynamic call.
        ExprKind::IndirectCall { callee, args, func }
            if *func == DYNAMIC_FUNCTION && matches!(callee.kind, ExprKind::Local(_)) =>
        {
            if let ExprKind::Local(slot) = callee.kind {
                uses.entry(slot).or_default().calls += 1;
            }
            for arg in args.iter_mut() {
                tally_expr(arg, uses);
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

struct Walk<'a> {
    singles: &'a HashMap<LocalSlot, u32>,
    callees: &'a [Callee],
    /// Calls rewritten, per slot.
    rewritten: HashMap<LocalSlot, usize>,
    report: &'a mut ConcreteReport,
}

impl Walk<'_> {
    fn stmts(&mut self, stmts: &mut [Stmt], bound: &mut HashSet<LocalSlot>) {
        for stmt in stmts {
            match stmt {
                Stmt::Let { slot, init } => {
                    self.expr(init, bound);
                    if self.singles.contains_key(slot) {
                        bound.insert(*slot);
                    }
                }
                // A group is emitted inline and introduces no scope.
                Stmt::Group(body) => self.stmts(body, bound),
                // A nested list is one scope: what a `let` in it binds is seen by
                // the statements after it in the same list, and by nothing outside.
                Stmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    self.expr(cond, bound);
                    self.scoped(then_body, bound);
                    self.scoped(else_body, bound);
                }
                Stmt::While { cond, body } => {
                    self.expr(cond, bound);
                    self.scoped(body, bound);
                }
                Stmt::DoWhile { body, cond } => {
                    self.scoped(body, bound);
                    self.expr(cond, bound);
                }
                Stmt::For {
                    init,
                    cond,
                    update,
                    body,
                } => {
                    // The initializer runs before the condition, the update and
                    // the body on every entry of the loop.
                    let mut inner = bound.clone();
                    if let Some(init) = init {
                        self.stmts(std::slice::from_mut(&mut **init), &mut inner);
                    }
                    self.expr(cond, &inner);
                    if let Some(update) = update {
                        self.expr(update, &inner);
                    }
                    self.scoped(body, &inner);
                }
                Stmt::ForOf {
                    iterator,
                    done,
                    next,
                    body,
                    ..
                } => {
                    self.expr(iterator, bound);
                    self.expr(done, bound);
                    self.expr(next, bound);
                    self.scoped(body, bound);
                }
                Stmt::Labeled { body, .. } => {
                    self.scoped(std::slice::from_mut(&mut **body), bound);
                }
                Stmt::Try {
                    body,
                    catches,
                    finally_body,
                } => {
                    self.scoped(body, bound);
                    for catch in catches.iter_mut() {
                        self.scoped(&mut catch.body, bound);
                    }
                    if let Some(finally_body) = finally_body {
                        self.scoped(finally_body, bound);
                    }
                }
                Stmt::BoxedLet { init, .. } | Stmt::Expr(init) | Stmt::Throw(init) => {
                    self.expr(init, bound);
                }
                Stmt::Return(value) => {
                    if let Some(value) = value {
                        self.expr(value, bound);
                    }
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
        }
    }

    /// A nested statement list: sees what was bound on entry, adds nothing to
    /// what follows.
    fn scoped(&mut self, stmts: &mut [Stmt], bound: &HashSet<LocalSlot>) {
        let mut inner = bound.clone();
        self.stmts(stmts, &mut inner);
    }

    fn expr(&mut self, expr: &mut Expr, bound: &HashSet<LocalSlot>) {
        for child in expr_children(expr) {
            self.expr(child, bound);
        }
        let span = expr.span;
        let ExprKind::IndirectCall { callee, args, func } = &mut expr.kind else {
            return;
        };
        if *func != DYNAMIC_FUNCTION {
            return;
        }
        let ExprKind::Local(slot) = callee.kind else {
            return;
        };
        let Some(&closure) = self.singles.get(&slot) else {
            return;
        };
        if !bound.contains(&slot) {
            self.report.bails.push(ConcreteBail::NotBound);
            return;
        }
        let Some(target) = self.callees.get(closure as usize) else {
            return;
        };
        if !target.shape_ok {
            self.report.bails.push(ConcreteBail::ClosureShape);
            return;
        }
        if !(scalar(target.return_ty) || target.return_ty == Ty::Any) {
            self.report.bails.push(ConcreteBail::ReturnType);
            return;
        }
        if args.len() != target.params.len() {
            self.report.bails.push(ConcreteBail::Arity);
            return;
        }
        let argument_ok = |arg: &Expr, param: Ty| {
            if param == Ty::Any {
                arg.ty == Ty::Any || scalar(arg.ty)
            } else {
                arg.ty == param && scalar(param)
            }
        };
        if !args
            .iter()
            .zip(&target.params)
            .all(|(arg, &param)| argument_ok(arg, param))
        {
            self.report.bails.push(ConcreteBail::ArgumentType);
            return;
        }
        for (arg, &param) in args.iter_mut().zip(&target.params) {
            if param == Ty::Any && arg.ty != Ty::Any {
                let value = std::mem::replace(
                    arg,
                    Expr {
                        kind: ExprKind::Error,
                        ty: Ty::Error,
                        span,
                    },
                );
                let value_span = value.span;
                *arg = Expr {
                    kind: ExprKind::BoxAny {
                        value: Box::new(value),
                    },
                    ty: Ty::Any,
                    span: value_span,
                };
            }
        }
        *func = closure_func_index(closure);
        self.report.rewritten += 1;
        *self.rewritten.entry(slot).or_default() += 1;
        if target.return_ty != Ty::Any {
            let mut call = std::mem::replace(
                expr,
                Expr {
                    kind: ExprKind::Error,
                    ty: Ty::Error,
                    span,
                },
            );
            call.ty = target.return_ty;
            *expr = Expr {
                kind: ExprKind::BoxAny {
                    value: Box::new(call),
                },
                ty: Ty::Any,
                span,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::check;
    use zun_syntax::oxc::parse_subset;

    fn checked(src: &str) -> Program {
        let mut diags = Vec::new();
        let ast = parse_subset(src, true).expect("oxc parse");
        let hir = check(src, &ast, &mut diags);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        hir
    }

    /// Concrete `IndirectCall` func indices left in `subject`.
    fn concrete_calls(src: &str) -> usize {
        let hir = checked(src);
        let subject = hir
            .functions
            .iter()
            .find(|f| f.name == "subject")
            .expect("the fixture declares `subject`");
        let mut found = 0;
        for stmt in &subject.body {
            let stmt: &mut Stmt = &mut stmt.clone();
            count_stmt(stmt, &mut found);
        }
        found
    }

    fn count_stmt(stmt: &mut Stmt, found: &mut usize) {
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for expr in exprs {
            count_expr(expr, found);
        }
        for child in children {
            count_stmt(child, found);
        }
    }

    fn count_expr(expr: &mut Expr, found: &mut usize) {
        if let ExprKind::IndirectCall { func, .. } = &expr.kind {
            if crate::hir::as_closure_function(*func).is_some() {
                *found += 1;
            }
        }
        for child in expr_children(expr) {
            count_expr(child, found);
        }
    }

    #[test]
    fn a_const_arrow_called_in_a_loop_is_concrete() {
        let src = "function subject(n: number): number {
            const f = (x: number): number => x + 1;
            let s = 0;
            for (let i = 0; i < n; i++) { s += f(i); }
            return s;
        }";
        assert_eq!(concrete_calls(src), 1);
    }

    #[test]
    fn an_untyped_parameter_boxes_a_scalar_argument() {
        let src = "function subject(n: number): number {
            const f = (x) => x;
            let s = 0;
            for (let i = 0; i < n; i++) { s += f(i) as number; }
            return s;
        }";
        assert_eq!(concrete_calls(src), 1);
    }

    #[test]
    fn a_closure_bound_inside_a_loop_body_is_concrete() {
        let src = "function subject(n: number): number {
            let s = 0;
            for (let i = 0; i < n; i++) {
                const k = i;
                const f = (x: number): number => x + k;
                s += f(1);
            }
            return s;
        }";
        assert_eq!(concrete_calls(src), 1);
    }

    #[test]
    fn a_reassigned_variable_stays_dynamic() {
        let src = "function subject(n: number): number {
            let f = (x: number): number => x + 1;
            if (n > 5) { f = (x: number): number => x + 2; }
            return f(n);
        }";
        assert_eq!(concrete_calls(src), 0);
    }

    #[test]
    fn two_callees_on_different_paths_stay_dynamic() {
        let src = "function subject(n: number): number {
            const f = n > 5 ? (x: number): number => x + 1 : (x: number): number => x + 2;
            return f(n);
        }";
        assert_eq!(concrete_calls(src), 0);
    }

    #[test]
    fn a_wrong_arity_stays_dynamic_and_is_not_retyped() {
        let src = "function subject(n: number): number {
            const f = (x: number, y: number): number => x + y;
            return f(n);
        }";
        assert_eq!(concrete_calls(src), 0);
    }

    #[test]
    fn a_closure_mutated_by_a_capture_stays_dynamic() {
        let src = "function subject(n: number): number {
            let f = (x: number): number => x + 1;
            const swap = () => { f = (x: number): number => x * 2; };
            swap();
            return f(n);
        }";
        assert_eq!(concrete_calls(src), 0);
    }
}
