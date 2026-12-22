//! Exact-type devirtualisation (the `virtual` row of `bench/dotnet`).
//!
//! A `callvirt` whose receiver is a local that provably holds an instance of
//! one exact class is a direct call to that class's override. This is what
//! RyuJIT does to the same program: `lvSingleDef` from the IL prescan
//! (`jit/fgbasic.cpp:2538`), `lvaUpdateClass` on the store
//! (`jit/importer.cpp:7100`), then `impDevirtualizeCall` reading the local's
//! exact class (`jit/importercalls.cpp:10097`). It runs there, and here,
//! *before* inlining, because the direct call it produces is what the inliner
//! can then take.
//!
//! The dispatch itself is not where the time is: Zun emits three loads and an
//! indirect call, the same count CoreCLR does, and at ~4 ns per call the
//! critical path is the accumulator, not the dispatch. This pass is the
//! enabler. A `StaticCall` names one body, so [`crate::inline`] can turn
//! `const a: Shape = new Sq(); a.area()` into the constant it returns.
//!
//! # The proof
//!
//! Prove-or-bail, in the spirit of [`crate::scalar_literals`]. A slot holds an
//! exact class when, across the whole body:
//!
//! * exactly one `Stmt::Let` binds it, and that initializer allocates a named
//!   class (`New`, or `NewWithConstructor` that does not write its own slot),
//! * nothing ever assigns to it -- no `Assign`, no `CellStore`, no `ForOf`
//!   binding, no `catch` binding, no `NewWithConstructor` result slot,
//! * it is never captured, because a closure could run between the binding
//!   and the call and this pass does not examine closure bodies for writes.
//!
//! Reads are unrestricted: a read cannot change what a slot holds. This is the
//! same single-definition rule RyuJIT applies, and it is why no runtime type
//! test is needed -- unlike *guarded* devirtualisation, which this pass does
//! not attempt.
//!
//! Note what the rule does **not** need: the class being final, or having no
//! subclasses. `Sq` may be extended freely; the local still holds a `Sq`.
//! Zun's metadata carries no final/sealed flag, and this pass does not want
//! one.

use std::collections::HashMap;

use crate::hir::{
    CaptureSource, Class, ClassIndex, Expr, ExprKind, FuncIndex, Function, LocalSlot, Program, Stmt,
};
use crate::loop_counters::{expr_children, parts};

/// What one run of the pass changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DevirtReport {
    /// Virtual call sites turned into direct calls.
    pub devirtualized: usize,
    /// Sites whose receiver was an exact class, but whose class had no method
    /// of that name. Not expected for a checked program; counted rather than
    /// asserted, and the call is left virtual.
    pub unresolved: usize,
    /// Sites left virtual because the override's signature differs from the
    /// statically resolved method's. See [`Signature`].
    pub incompatible: usize,
}

/// Rewrite every `MethodCall` on a provably exact receiver into the
/// `StaticCall` naming the override it would have dispatched to.
pub fn devirtualize_exact_calls(program: &mut Program) -> DevirtReport {
    let mut report = DevirtReport::default();
    // Debugging and A/B switch, like `ZUN_NO_COUNTER_PROMOTION`.
    if std::env::var_os("ZUN_NO_DEVIRT").is_some() {
        return report;
    }
    let table = MethodTable::build(&program.classes, &program.functions);
    for index in 0..program.functions.len() {
        let mut body = std::mem::take(&mut program.functions[index].body);
        devirtualize_body(&mut body, &table, &mut report);
        program.functions[index].body = body;
    }
    for index in 0..program.closures.len() {
        let mut body = std::mem::take(&mut program.closures[index].body);
        devirtualize_body(&mut body, &table, &mut report);
        program.closures[index].body = body;
    }
    report
}

/// Instance-method name to function index, per class, with the base chain
/// walked most-derived first. Mirrors `class_layout::method_of`, which is not
/// reachable from here: the checker is gone by the time the HIR passes run.
struct MethodTable {
    by_class: Vec<HashMap<String, FuncIndex>>,
    bases: Vec<Option<ClassIndex>>,
    names: Vec<String>,
    signatures: Vec<Signature>,
}

/// What must match between the statically resolved method and the override
/// before a `callvirt` may become a `call`.
///
/// `callvirt` adapts arity at run time (`zun_interp`'s `call_inner` pads or
/// drops arguments); `call` does not, and the verifier pops exactly the
/// callee's parameter count. So devirtualising `base.a(x)` to an override
/// declared `a(x, y?)` leaves the site one operand short, and the method fails
/// verification with `StackUnderflow` rather than running slower. Shipped once,
/// in `3e4eaa8e`, and caught by `tests/classes/overrides-with-other-parameters`.
///
/// The receiver's own type is excluded deliberately: slot 0 is the instance,
/// and an override legitimately narrows it to its own class.
#[derive(PartialEq)]
struct Signature {
    param_count: u16,
    params: Vec<crate::hir::Ty>,
    rest_param: Option<u16>,
    return_ty: crate::hir::Ty,
    is_async: bool,
    is_generator: bool,
    declares_this: bool,
}

impl Signature {
    fn of(f: &Function) -> Self {
        Self {
            param_count: f.param_count,
            // Slot 0 is the receiver; compare only the declared parameters.
            params: f
                .locals
                .iter()
                .take(f.param_count as usize)
                .skip(1)
                .cloned()
                .collect(),
            rest_param: f.rest_param,
            return_ty: f.return_ty.clone(),
            is_async: f.is_async,
            is_generator: f.is_generator,
            declares_this: f.declares_this,
        }
    }
}

impl MethodTable {
    fn build(classes: &[Class], functions: &[Function]) -> Self {
        let by_class = classes
            .iter()
            .map(|class| {
                class
                    .methods
                    .iter()
                    .filter_map(|&m| {
                        let f = functions.get(m as usize)?;
                        // A class-static member is never a dispatch target.
                        (!f.is_static).then(|| (f.name.clone(), m))
                    })
                    .collect()
            })
            .collect();
        Self {
            by_class,
            bases: classes.iter().map(|class| class.base).collect(),
            names: functions.iter().map(|f| f.name.clone()).collect(),
            signatures: functions.iter().map(Signature::of).collect(),
        }
    }

    /// Whether a site resolved to `func` may be rewritten to call `target`.
    /// See [`Signature`] for why anything but an exact match is refused.
    fn signatures_agree(&self, func: FuncIndex, target: FuncIndex) -> bool {
        if func == target {
            return true;
        }
        match (
            self.signatures.get(func as usize),
            self.signatures.get(target as usize),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// The override of `name` an instance of `class` dispatches to.
    fn resolve(&self, class: ClassIndex, name: &str) -> Option<FuncIndex> {
        let mut current = Some(class);
        while let Some(index) = current {
            if let Some(&f) = self.by_class.get(index as usize)?.get(name) {
                return Some(f);
            }
            current = *self.bases.get(index as usize)?;
        }
        None
    }

    fn name_of(&self, func: FuncIndex) -> Option<&str> {
        self.names.get(func as usize).map(String::as_str)
    }
}

fn devirtualize_body(body: &mut [Stmt], table: &MethodTable, report: &mut DevirtReport) {
    let mut tally = Tally::default();
    tally_stmts(body, &mut tally);
    let mut exact: HashMap<LocalSlot, ClassIndex> = HashMap::new();
    collect_exact(body, &tally, &mut exact);
    if exact.is_empty() {
        return;
    }
    rewrite_stmts(body, &exact, table, report);
}

// --- the proof: who touches a slot ----------------------------------------

/// Per-slot mention tallies, the shape `loop_counters` uses.
#[derive(Default, Clone, Copy)]
struct Mentions {
    lets: usize,
    assigns: usize,
    captured: bool,
}

#[derive(Default)]
struct Tally {
    slots: HashMap<LocalSlot, Mentions>,
}

impl Tally {
    fn at(&mut self, slot: LocalSlot) -> &mut Mentions {
        self.slots.entry(slot).or_default()
    }

    fn get(&self, slot: LocalSlot) -> Mentions {
        self.slots.get(&slot).copied().unwrap_or_default()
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

/// Slots bound exactly once, never written and never captured, whose binding
/// allocates a named class.
fn collect_exact(
    stmts: &mut [Stmt],
    tally: &Tally,
    out: &mut HashMap<LocalSlot, ClassIndex>,
) {
    for stmt in stmts {
        if let Stmt::Let { slot, init } = stmt {
            let m = tally.get(*slot);
            if m.lets == 1 && m.assigns == 0 && !m.captured {
                if let Some(class) = allocated_class(init) {
                    out.insert(*slot, class);
                }
            }
        }
        let mut exprs = Vec::new();
        let mut inner = Vec::new();
        parts(stmt, &mut exprs, &mut inner);
        for s in inner {
            collect_exact(std::slice::from_mut(s), tally, out);
        }
    }
}

/// The class an initializer certainly allocates, if any.
fn allocated_class(expr: &Expr) -> Option<ClassIndex> {
    match &expr.kind {
        ExprKind::New { class, .. } => Some(*class),
        ExprKind::NewWithConstructor {
            class,
            result_slot: None,
            ..
        } => Some(*class),
        _ => None,
    }
}

// --- the rewrite ----------------------------------------------------------

fn rewrite_stmts(
    stmts: &mut [Stmt],
    exact: &HashMap<LocalSlot, ClassIndex>,
    table: &MethodTable,
    report: &mut DevirtReport,
) {
    for stmt in stmts {
        let mut exprs = Vec::new();
        let mut inner = Vec::new();
        parts(stmt, &mut exprs, &mut inner);
        for e in exprs {
            rewrite_expr(e, exact, table, report);
        }
        for s in inner {
            rewrite_stmts(std::slice::from_mut(s), exact, table, report);
        }
    }
}

fn rewrite_expr(
    expr: &mut Expr,
    exact: &HashMap<LocalSlot, ClassIndex>,
    table: &MethodTable,
    report: &mut DevirtReport,
) {
    for child in expr_children(expr) {
        rewrite_expr(child, exact, table, report);
    }
    let ExprKind::MethodCall { func, args } = &expr.kind else {
        return;
    };
    let Some(ExprKind::Local(slot)) = args.first().map(|a| &a.kind) else {
        return;
    };
    let Some(&class) = exact.get(slot) else {
        return;
    };
    let Some(target) = table.name_of(*func).and_then(|name| table.resolve(class, name)) else {
        report.unresolved += 1;
        return;
    };
    // The argument list at this site was built for `func`'s signature. `call`
    // does not adapt arity the way `callvirt` does, so an override that
    // declares different parameters must stay virtual.
    if !table.signatures_agree(*func, target) {
        report.incompatible += 1;
        return;
    }
    let taken = std::mem::replace(&mut expr.kind, ExprKind::Null);
    let ExprKind::MethodCall { args, .. } = taken else {
        unreachable!("matched immediately above");
    };
    expr.kind = ExprKind::StaticCall { func: target, args };
    report.devirtualized += 1;
}
