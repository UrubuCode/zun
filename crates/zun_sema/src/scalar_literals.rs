//! Scalar replacement of object literals (study item 6).
//!
//! An object literal bound to a `const`/`let` whose *every* use is a
//! static-name property read or write is not an object at all: nothing can
//! observe its identity, its key order or its existence. Such a literal is
//! replaced by one local per property, and the allocation, the string-keyed
//! dictionary and the per-field boxing go away.
//!
//! # Why this is worth a pass
//!
//! Measured at `69dbc9ff` with the release CLI, 300k iterations inside a
//! function (so the loop reaches Tier 1), per iteration:
//!
//! ```text
//! for (..) { const o = { x: i, y: i }; a += o.x; }   1136 ns
//! for (..) { const o = new P(i, i);    a += o.x; }     32 ns
//! floor (empty loop)                                  0.50 ns
//! ```
//!
//! 35x for the same work, and a direct contradiction of the project's rule
//! that typed code stays on the static path. `zun disasm` explains it: the
//! literal is `new.dynamic` plus `box.any` + `stdyn.init` per field, read back
//! with `lddyn`, and `ZUN_JIT_TRACE` reports `method run stays interpreted:
//! opcode NewDynamic` -- one literal pins the whole method to Tier 0.
//!
//! This pass removes both halves: no dictionary, and no un-lowerable opcode,
//! so the loop becomes JIT-eligible. It changes the IL rather than the JIT, so
//! both tiers run the same cheaper instructions and equivalence is preserved by
//! construction.
//!
//! What it does *not* remove is the `any` type of the read. The pass restores
//! it with `BoxAny`, so `a += o.x` still pays two `box.any` and the bridged
//! `call.builtin` of the dynamic `+`. Same loop on the *debug* CLI (so these
//! figures compare only with each other), 300k iterations: 11680 ns before,
//! 2010 ns after, against 703 ns for the class and 3.3 ns for the empty loop.
//! The rest is that `+`; see `docs/refactor-findings.md`.
//!
//! # The proof
//!
//! Prove-or-bail in the spirit of [`crate::inline`]: a candidate is accepted
//! only when every mention of its slot in the whole body is one of
//!
//! * the single `Stmt::Let` that binds the literal,
//! * `DynamicGet { object: Local(slot), name }` with a name the literal has,
//! * `DynamicSet { object: Local(slot), name, .. }` with a name it has.
//!
//! Anything else -- a bare `Local` read, an assignment, a closure cell, a
//! `for..of` binding -- is counted as `other` and the candidate is dropped.
//! That single rule is what rejects every way the object could be observed,
//! because each of them must read the binding as a whole value:
//! `o === p`/`instanceof` (identity), `o[k]`, `{...o}`, `Object.keys(o)`,
//! `JSON.stringify(o)`, `for (k in o)`, `delete o.x`, passing it, returning it,
//! storing it, capturing it. Property **enumeration order** is observable, so
//! none of those may be reachable; the `other` count is that test.
//!
//! A write needs one more rule. `{x: 1}` followed by `o.x = "text"` then `o.x`
//! must answer `"text"`, not `NaN`: a property that is ever written keeps an
//! `Any` slot and stores the boxed value as written. Only a read-only property
//! is peeled out of its `box.any` into a machine-typed slot.
//!
//! # An object a callee builds (escape analysis)
//!
//! The same proof answers a wider question -- does this allocation outlive the
//! frame that made it -- for a binding initialised by a *call* of a callee whose
//! body is `return { plain data }` ([`crate::inline::LiteralCallees`]). A second
//! run after inlining expands the call to the callee's literal (arguments
//! substituted under the inliner's own ordering rules) only for a binding the
//! proof accepts; a refused call is left as written, so no `NewDynamic` is ever
//! inlined into a loop that could not then lose it. The binding may be typed
//! `any` (a callee's inferred return type is `any`): the proof never reads the
//! slot type, because every whole-value read of the binding is an `other`
//! mention. Both widenings are off under `ZUN_NO_ESCAPE_ANALYSIS=1`.
//!
//! # What it deliberately does not do
//!
//! A computed key, a spread, a method shorthand, a getter/setter, `__proto__`
//! or a duplicate key makes the literal itself unrepresentable as locals, so
//! the literal is not a candidate ([`ScalarBail`] says which).
//!
//! A read in the temporal dead zone (`if (c) { a += o.x } const o = {x: 1}` in
//! one loop body) is a `ReferenceError` in JS; this pass does not model TDZ, so
//! such a read would see the previous iteration's scalar instead of whatever
//! Tier 0 does with an unwritten slot. Both are wrong against node, and the
//! shape cannot occur in a program node accepts.

use std::collections::{HashMap, HashSet};

use crate::hir::{
    Expr, ExprKind, LocalSlot, ObjectEntry, ObjectKey, Program, Stmt, Ty,
};
use crate::inline::LiteralCallees;
use crate::loop_counters::{expr_children, parts};

/// Why a let-bound object literal was not scalarised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScalarBail {
    /// The bound slot is not a `DynamicObject` local (an `any` binding, ...).
    NotObjectSlot,
    /// A computed key: `{ [k]: v }`.
    ComputedKey,
    /// A spread, method shorthand, getter or setter inside the literal.
    NotPlainData,
    /// A `__proto__` key, which sets the prototype rather than a property.
    ProtoKey,
    /// The same name twice: `{ x: 1, x: 2 }`.
    DuplicateKey,
    /// An entry value (or the binding) failed to type-check.
    Poisoned,
    /// The slot is bound more than once (`let o = {..}; o = {..}`).
    Reassigned,
    /// Some use is not a static-name property access on the binding, so the
    /// object could be observed as an object.
    Escapes,
}

/// The outcome of running the pass over a program.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScalarReport {
    /// Number of literals replaced by per-property locals.
    pub scalarized: usize,
    /// Every rejected literal, by reason.
    pub bails: Vec<ScalarBail>,
}

/// `__proto__` in a literal sets the prototype; it is never a property.
const PROTO: &str = "__proto__";

/// Whether the escape-analysis widening is on: callees that return a plain
/// object literal are inlined, and the pass runs a second time over the inlined
/// result. `ZUN_NO_ESCAPE_ANALYSIS=1` restores the single early pass exactly.
pub fn escape_analysis_enabled() -> bool {
    std::env::var_os("ZUN_NO_ESCAPE_ANALYSIS").is_none()
}

/// The second run, after inlining: literals an inlined callee returned are now
/// visible in the caller's own body. Idempotent over what the first run left.
pub fn scalarize_inlined_literals(program: &mut Program) -> ScalarReport {
    if !escape_analysis_enabled() {
        return ScalarReport::default();
    }
    run(program, true)
}

/// Replace provably-unobservable object literals in every function and closure.
pub fn scalarize_object_literals(program: &mut Program) -> ScalarReport {
    run(program, false)
}

fn run(program: &mut Program, expand_calls: bool) -> ScalarReport {
    let mut report = ScalarReport::default();
    // Debugging and A/B switch: `ZUN_NO_SCALAR_LITERALS=1` leaves every literal
    // as written.
    if std::env::var_os("ZUN_NO_SCALAR_LITERALS").is_some() {
        return report;
    }
    let wide = escape_analysis_enabled();
    // Built from the program before any body is mutably borrowed.
    let callees = (wide && expand_calls).then(|| crate::inline::literal_callees(program));
    let callees = callees.as_ref();
    for function in &mut program.functions {
        if function.is_async || function.is_generator {
            continue;
        }
        scalarize_body(&mut function.locals, &mut function.body, wide, callees, &mut report);
    }
    for closure in &mut program.closures {
        if closure.is_async || closure.is_generator {
            continue;
        }
        scalarize_body(&mut closure.locals, &mut closure.body, wide, callees, &mut report);
    }
    report
}

/// Mentions of one candidate slot in a body.
#[derive(Default)]
struct Uses {
    /// `Stmt::Let` bindings of the slot.
    lets: usize,
    /// Property names written through the binding.
    written: HashSet<String>,
    /// Any mention that is not the `let` or a static-name property access.
    other: usize,
}

/// A literal that may be replaceable, keyed by its bound slot.
struct Candidate {
    /// The literal's keys, in source order.
    names: Vec<String>,
    /// The literal a call expands to, when the binding was initialised by a
    /// call of a literal-returning callee. Installed only if the proof accepts
    /// the candidate; a refused call is left exactly as written.
    expanded: Option<Expr>,
}

fn scalarize_body(
    locals: &mut Vec<Ty>,
    body: &mut [Stmt],
    wide: bool,
    callees: Option<&LiteralCallees>,
    report: &mut ScalarReport,
) {
    let mut candidates: HashMap<LocalSlot, Candidate> = HashMap::new();
    find_candidates(body, locals, wide, callees, &mut candidates, report);
    if candidates.is_empty() {
        return;
    }
    let mut uses: HashMap<LocalSlot, Uses> = candidates
        .keys()
        .map(|slot| (*slot, Uses::default()))
        .collect();
    tally_stmts(body, &candidates, &mut uses);
    // One binding, and no mention the proof does not cover. Slot order, not
    // hash order, so the reported bail list is the same on every run.
    let mut plans: HashMap<LocalSlot, Plan> = HashMap::new();
    let mut slots: Vec<LocalSlot> = candidates.keys().copied().collect();
    slots.sort_unstable();
    for slot in &slots {
        let candidate = &candidates[slot];
        let u = &uses[slot];
        if u.lets != 1 {
            report.bails.push(ScalarBail::Reassigned);
            continue;
        }
        if u.other != 0 {
            report.bails.push(ScalarBail::Escapes);
            continue;
        }
        plans.insert(
            *slot,
            Plan {
                // Slots are allocated by `allocate`, which has the entry values
                // in hand; this records only which names stay boxed.
                written: u.written.clone(),
                fields: HashMap::new(),
                names: candidate.names.clone(),
            },
        );
    }
    if plans.is_empty() {
        return;
    }
    install_expansions(body, &mut candidates, &plans);
    // Slots are allocated before anything is rewritten, so an access that the
    // walk reaches before the `let` (only possible in a temporal-dead-zone
    // read, see the module comment) still resolves to a slot.
    allocate(body, locals, &mut plans);
    rewrite_stmts(body, &plans);
    report.scalarized += plans.len();
}

/// Replace each accepted call-initialised binding's call by the literal it
/// expanded to, so `allocate` and `rewrite_stmts` see a literal like any other.
fn install_expansions(
    stmts: &mut [Stmt],
    candidates: &mut HashMap<LocalSlot, Candidate>,
    plans: &HashMap<LocalSlot, Plan>,
) {
    for stmt in stmts {
        if let Stmt::Let { slot, init } = stmt {
            if plans.contains_key(slot) {
                if let Some(expanded) = candidates.get_mut(slot).and_then(|c| c.expanded.take()) {
                    *init = expanded;
                }
            }
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for child in children {
            install_expansions(std::slice::from_mut(child), candidates, plans);
        }
    }
}

/// How one accepted literal becomes locals.
struct Plan {
    /// Names written through the binding: these keep an `Any` slot.
    written: HashSet<String>,
    /// Property name -> its local slot and that slot's type.
    fields: HashMap<String, (LocalSlot, Ty)>,
    /// The literal's keys, in source order.
    names: Vec<String>,
}

/// A type that gets a machine local, so peeling a read-only property out of its
/// `box.any` is a win. Mirrors the kinds `zun_ilgen::jitkind_byte` maps to
/// something other than `Other`, minus the reference kinds, which gain nothing
/// here and would need the box back at every read anyway.
fn peelable(ty: Ty) -> bool {
    matches!(ty, Ty::F64 | Ty::F32 | Ty::Boolean | Ty::String) || ty.is_int()
}

/// Every `let` of a `DynamicObject` slot initialised from a plain-data literal.
fn find_candidates(
    stmts: &mut [Stmt],
    locals: &[Ty],
    wide: bool,
    callees: Option<&LiteralCallees>,
    out: &mut HashMap<LocalSlot, Candidate>,
    report: &mut ScalarReport,
) {
    for stmt in stmts {
        if let Stmt::Let { slot, init } = stmt {
            if let ExprKind::DynamicObjectLiteral { entries } = &init.kind {
                match candidate(*slot, locals, wide, init.ty, entries) {
                    Ok(c) => {
                        out.insert(*slot, c);
                    }
                    Err(reason) => report.bails.push(reason),
                }
            } else if let Some(expanded) = callees.and_then(|c| c.expand(init)) {
                // Not yet rewritten: the call stays in the body until the proof
                // has accepted the binding.
                if let ExprKind::DynamicObjectLiteral { entries } = &expanded.kind {
                    match candidate(*slot, locals, wide, expanded.ty, entries) {
                        Ok(mut c) => {
                            c.expanded = Some(expanded);
                            out.insert(*slot, c);
                        }
                        Err(reason) => report.bails.push(reason),
                    }
                }
            }
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for child in children {
            find_candidates(std::slice::from_mut(child), locals, wide, callees, out, report);
        }
    }
}

fn candidate(
    slot: LocalSlot,
    locals: &[Ty],
    wide: bool,
    init_ty: Ty,
    entries: &[ObjectEntry],
) -> Result<Candidate, ScalarBail> {
    // `wide` also accepts an `any` binding: a callee's inferred return type is
    // `any`, so the slot an inlined `const p = mk(i)` binds is `any` although
    // its initialiser is a literal. The proof never looks at the slot type --
    // every bare read of the binding is an `other` mention -- so the type only
    // says how much the checker knew, not what the object can do.
    let object_like = |ty: Option<&Ty>| match ty {
        Some(Ty::DynamicObject) => true,
        Some(Ty::Any) => wide,
        _ => false,
    };
    if !object_like(locals.get(slot as usize)) || !object_like(Some(&init_ty)) {
        return Err(ScalarBail::NotObjectSlot);
    }
    let mut names = Vec::new();
    for entry in entries {
        let ObjectEntry::Data { key, value } = entry else {
            return Err(ScalarBail::NotPlainData);
        };
        let ObjectKey::Named(name) = key else {
            return Err(ScalarBail::ComputedKey);
        };
        if name == PROTO {
            return Err(ScalarBail::ProtoKey);
        }
        if names.iter().any(|n: &String| n == name) {
            return Err(ScalarBail::DuplicateKey);
        }
        if value.ty == Ty::Error {
            return Err(ScalarBail::Poisoned);
        }
        names.push(name.clone());
    }
    Ok(Candidate {
        names,
        expanded: None,
    })
}

fn mark_other(uses: &mut HashMap<LocalSlot, Uses>, slot: LocalSlot) {
    if let Some(u) = uses.get_mut(&slot) {
        u.other += 1;
    }
}

fn tally_stmts(
    stmts: &mut [Stmt],
    candidates: &HashMap<LocalSlot, Candidate>,
    uses: &mut HashMap<LocalSlot, Uses>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { slot, .. } => {
                if let Some(u) = uses.get_mut(slot) {
                    u.lets += 1;
                }
            }
            // A cell-backed binding is reachable from a closure, and a `for..of`
            // or `catch` binding is written by the runtime: neither is a literal
            // this pass can account for.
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
            tally_expr(expr, candidates, uses);
        }
        for child in children {
            tally_stmts(std::slice::from_mut(child), candidates, uses);
        }
    }
}

/// The candidate slot a static-name access reads, when `object` is exactly the
/// binding and `name` is one of the literal's keys.
fn accessed<'a>(
    object: &Expr,
    name: &str,
    candidates: &'a HashMap<LocalSlot, Candidate>,
) -> Option<(LocalSlot, &'a Candidate)> {
    let ExprKind::Local(slot) = object.kind else {
        return None;
    };
    let candidate = candidates.get(&slot)?;
    // A name the literal does not have would add a property, which this pass
    // has no slot for (and `o.z` after `o.z = 1` must not read a stale slot).
    candidate.names.iter().any(|n| n == name).then_some((slot, candidate))
}

fn tally_expr(
    expr: &mut Expr,
    candidates: &HashMap<LocalSlot, Candidate>,
    uses: &mut HashMap<LocalSlot, Uses>,
) {
    match &mut expr.kind {
        // A static-name read: the only child is the binding, and it is not
        // observed as an object, so do not descend into it.
        ExprKind::DynamicGet { object, name } => {
            if accessed(object, name, candidates).is_some() {
                return;
            }
        }
        // A static-name write: the binding is not observed, but the stored
        // value still is an expression of its own.
        ExprKind::DynamicSet { object, name, value } => {
            if let Some((slot, _)) = accessed(object, name, candidates) {
                if let Some(u) = uses.get_mut(&slot) {
                    u.written.insert(name.clone());
                }
                tally_expr(value, candidates, uses);
                return;
            }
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
        ExprKind::Closure { captures, .. } => {
            for c in captures.iter() {
                mark_other(uses, c.capture.outer_slot);
                if let crate::hir::CaptureSource::Local(slot) = c.capture.source {
                    mark_other(uses, slot);
                }
            }
        }
        _ => {}
    }
    for child in expr_children(expr) {
        tally_expr(child, candidates, uses);
    }
}

/// `value` as an `Any`-typed expression: entry values already are one, but a
/// peeled store has to be boxed back.
fn as_any(value: Expr) -> Expr {
    if value.ty == Ty::Any {
        return value;
    }
    let span = value.span;
    Expr {
        kind: ExprKind::BoxAny {
            value: Box::new(value),
        },
        ty: Ty::Any,
        span,
    }
}

/// The type of a property's slot: a read-only property is peeled out of its
/// `box.any` and keeps the boxed value's own type, a written one stays `Any`.
fn slot_ty(value: &Expr, written: bool) -> Ty {
    match &value.kind {
        ExprKind::BoxAny { value: inner } if !written && peelable(inner.ty) => inner.ty,
        _ => value.ty,
    }
}

/// The matching initializer, consuming the entry value.
fn slot_init(value: Expr, ty: Ty) -> Expr {
    if value.ty == ty {
        return value;
    }
    match value.kind {
        ExprKind::BoxAny { value: inner } => *inner,
        kind => Expr { kind, ..value },
    }
}

/// Give every accepted literal's properties a local slot.
fn allocate(stmts: &mut [Stmt], locals: &mut Vec<Ty>, plans: &mut HashMap<LocalSlot, Plan>) {
    for stmt in stmts {
        if let Stmt::Let { slot, init } = stmt {
            if let (Some(plan), ExprKind::DynamicObjectLiteral { entries }) =
                (plans.get_mut(slot), &init.kind)
            {
                for (entry, name) in entries.iter().zip(plan.names.clone()) {
                    let ObjectEntry::Data { value, .. } = entry else {
                        unreachable!("a candidate has data entries only");
                    };
                    let ty = slot_ty(value, plan.written.contains(&name));
                    plan.fields.insert(name, (locals.len() as LocalSlot, ty));
                    locals.push(ty);
                }
            }
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for child in children {
            allocate(std::slice::from_mut(child), locals, plans);
        }
    }
}

fn rewrite_stmts(stmts: &mut [Stmt], plans: &HashMap<LocalSlot, Plan>) {
    for stmt in stmts {
        if let Stmt::Let { slot, init } = stmt {
            if let Some(plan) = plans.get(slot) {
                let span = init.span;
                let taken = std::mem::replace(
                    init,
                    Expr {
                        kind: ExprKind::Error,
                        ty: Ty::Error,
                        span,
                    },
                );
                let ExprKind::DynamicObjectLiteral { entries } = taken.kind else {
                    unreachable!("a candidate is a literal");
                };
                let mut group = Vec::with_capacity(entries.len());
                for (entry, name) in entries.into_iter().zip(&plan.names) {
                    let ObjectEntry::Data { value, .. } = entry else {
                        unreachable!("a candidate has data entries only");
                    };
                    let (field, ty) = plan.fields[name];
                    let mut init = slot_init(value, ty);
                    rewrite_expr(&mut init, plans);
                    group.push(Stmt::Let { slot: field, init });
                }
                // `Group` is emitted inline and introduces no scope, so the
                // entries keep their source evaluation order exactly.
                *stmt = Stmt::Group(group);
                continue;
            }
        }
        let (mut exprs, mut children) = (Vec::new(), Vec::new());
        parts(stmt, &mut exprs, &mut children);
        for expr in exprs {
            rewrite_expr(expr, plans);
        }
        for child in children {
            rewrite_stmts(std::slice::from_mut(child), plans);
        }
    }
}

/// The slot and type a static-name access resolves to.
fn field_of(
    object: &Expr,
    name: &str,
    plans: &HashMap<LocalSlot, Plan>,
) -> Option<(LocalSlot, Ty)> {
    let ExprKind::Local(slot) = object.kind else {
        return None;
    };
    plans.get(&slot)?.fields.get(name).copied()
}

fn rewrite_expr(expr: &mut Expr, plans: &HashMap<LocalSlot, Plan>) {
    match &mut expr.kind {
        ExprKind::DynamicGet { object, name } => {
            if let Some((field, ty)) = field_of(object, name, plans) {
                let span = expr.span;
                // `as_any` restores the `Any` the surrounding expression was
                // checked against, so no consumer's type changes.
                *expr = as_any(Expr {
                    kind: ExprKind::Local(field),
                    ty,
                    span,
                });
                return;
            }
        }
        ExprKind::DynamicSet {
            object,
            name,
            value,
        } => {
            if let Some((field, _)) = field_of(object, name, plans) {
                rewrite_expr(value, plans);
                let span = expr.span;
                let value = std::mem::replace(
                    &mut **value,
                    Expr {
                        kind: ExprKind::Error,
                        ty: Ty::Error,
                        span,
                    },
                );
                // A written property keeps an `Any` slot (see the module
                // comment), so the boxed value is stored as written and the
                // assignment's own value stays `Any`.
                *expr = Expr {
                    kind: ExprKind::Assign {
                        slot: field,
                        value: Box::new(as_any(value)),
                    },
                    ty: Ty::Any,
                    span,
                };
                return;
            }
        }
        _ => {}
    }
    for child in expr_children(expr) {
        rewrite_expr(child, plans);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::check;
    use zun_syntax::oxc::parse_subset;

    /// The checked HIR, with the pass already applied (it runs inside `check`).
    fn checked(src: &str) -> Program {
        let mut diags = Vec::new();
        let ast = parse_subset(src, true).expect("oxc parse");
        let hir = check(src, &ast, &mut diags);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        hir
    }

    /// Bail reasons for `src`, named by the function they occur in.
    ///
    /// The pass is deterministic and removes exactly the literals it accepts,
    /// so running it a second time over the already-scalarised HIR re-derives
    /// the same verdict for every literal that is still there: `scalarized`
    /// must be zero and `bails` is the reason list of the first run, restricted
    /// to the function under test.
    fn bails(src: &str) -> Vec<ScalarBail> {
        let mut hir = checked(src);
        hir.functions.retain(|f| f.name == "subject");
        hir.closures.clear();
        let report = scalarize_object_literals(&mut hir);
        assert_eq!(report.scalarized, 0, "nothing is left to scalarise");
        report.bails
    }

    /// Object literals still allocated in `subject` after the pass.
    fn literals_left(src: &str) -> usize {
        let hir = checked(src);
        let subject = hir
            .functions
            .iter()
            .find(|f| f.name == "subject")
            .expect("the fixture declares `subject`");
        let mut found = 0;
        count_stmts(&subject.body, &mut found);
        found
    }

    fn count_stmts(stmts: &[Stmt], found: &mut usize) {
        for stmt in stmts {
            let stmt: &mut Stmt = &mut stmt.clone();
            let (mut exprs, mut children) = (Vec::new(), Vec::new());
            parts(stmt, &mut exprs, &mut children);
            for expr in exprs {
                count_expr(expr, found);
            }
            for child in children {
                count_stmts(std::slice::from_ref(child), found);
            }
        }
    }

    fn count_expr(expr: &mut Expr, found: &mut usize) {
        if matches!(expr.kind, ExprKind::DynamicObjectLiteral { .. }) {
            *found += 1;
        }
        for child in expr_children(expr) {
            count_expr(child, found);
        }
    }

    /// `Call` nodes still in `subject` after the pass.
    fn calls_left(src: &str) -> usize {
        let hir = checked(src);
        let subject = hir
            .functions
            .iter()
            .find(|f| f.name == "subject")
            .expect("the fixture declares `subject`");
        let mut found = 0;
        for stmt in &subject.body {
            let stmt: &mut Stmt = &mut stmt.clone();
            let (mut exprs, mut children) = (Vec::new(), Vec::new());
            parts(stmt, &mut exprs, &mut children);
            for expr in exprs {
                count_calls(expr, &mut found);
            }
        }
        found
    }

    fn count_calls(expr: &mut Expr, found: &mut usize) {
        if matches!(expr.kind, ExprKind::Call { .. }) {
            *found += 1;
        }
        for child in expr_children(expr) {
            count_calls(child, found);
        }
    }

    #[test]
    fn a_literal_only_read_by_name_is_replaced_by_locals() {
        let src = "function subject(): number { const o = { x: 1, y: 2 }; return o.x + o.y; }";
        assert_eq!(literals_left(src), 0);
        assert!(bails(src).is_empty());
    }

    #[test]
    fn a_literal_written_by_name_is_replaced_by_locals() {
        let src = "function subject(): number { const o = { x: 1 }; o.x = 5; return o.x; }";
        assert_eq!(literals_left(src), 0);
    }

    #[test]
    fn a_read_only_property_gets_a_machine_slot_and_a_written_one_stays_any() {
        // `o.x = "text"` after `{ x: 1 }` must answer `"text"`, so the written
        // property keeps its box; `y` is only read, so it is peeled to `f64`.
        let src = "function subject(): number { const o = { x: 1, y: 2 }; o.x = 5; return o.y; }";
        let hir = checked(src);
        let subject = hir.functions.iter().find(|f| f.name == "subject").expect("subject");
        let added = &subject.locals[subject.locals.len() - 2..];
        assert_eq!(added, [Ty::Any, Ty::F64]);
    }

    #[test]
    fn a_computed_key_is_not_a_candidate() {
        // A *string*-typed computed key is installed through
        // `objectDefineProperty` (see `check::literals`), so it arrives as an
        // `Install` entry; only a key the checker could not type as a string
        // reaches `ObjectKey::Computed`.
        let untyped = "function subject(): number { const k: any = \"x\"; const o = { [k]: 1 }; return 0; }";
        assert_eq!(bails(untyped), [ScalarBail::ComputedKey]);
        assert_eq!(literals_left(untyped), 1);
        let string_key = "function subject(): number { const k = \"x\"; const o = { [k]: 1 }; return 0; }";
        assert_eq!(bails(string_key), [ScalarBail::NotPlainData]);
    }

    #[test]
    fn a_spread_inside_the_literal_is_not_a_candidate() {
        let src = "function subject(): number { const s: any = 1; const o = { ...s, x: 1 }; return 0; }";
        assert_eq!(bails(src), [ScalarBail::NotPlainData]);
    }

    #[test]
    fn a_method_shorthand_is_not_a_candidate() {
        let src = "function subject(): number { const o = { f() { return 1; } }; return 0; }";
        assert_eq!(bails(src), [ScalarBail::NotPlainData]);
    }

    #[test]
    fn a_getter_is_not_a_candidate() {
        let src = "function subject(): number { const o = { get x() { return 1; } }; return 0; }";
        assert_eq!(bails(src), [ScalarBail::NotPlainData]);
    }

    #[test]
    fn a_proto_key_is_not_a_candidate() {
        let src = "function subject(): number { const o = { __proto__: null, x: 1 }; return 0; }";
        assert_eq!(bails(src), [ScalarBail::ProtoKey]);
    }

    #[test]
    fn a_duplicate_key_is_not_a_candidate() {
        let src = "function subject(): number { const o = { x: 1, x: 2 }; return 0; }";
        assert_eq!(bails(src), [ScalarBail::DuplicateKey]);
    }

    #[test]
    fn a_rebound_binding_is_refused() {
        let src = "function subject(): number { let o = { x: 1 }; o = { x: 2 }; return o.x; }";
        // Two literals share the slot: the second `let`-less store is an
        // `Assign`, which is an `other` mention, so both are refused.
        assert_eq!(literals_left(src), 2);
        assert!(!bails(src).is_empty());
    }

    #[test]
    fn a_binding_read_as_a_value_escapes() {
        for src in [
            "function subject(): number { const o = { x: 1 }; const p = o; return p.x; }",
            "function subject(): string { const o = { x: 1 }; return JSON.stringify(o); }",
            "function subject(): number { const o = { x: 1 }; return Object.keys(o).length; }",
            "function subject(): boolean { const o = { x: 1 }; const p = { x: 1 }; return o === p; }",
            "function subject(): string { const o = { x: 1 }; let s = \"\"; for (const k in o) { s += k; } return s; }",
            "function subject(): number { const o = { x: 1 }; const f = () => o.x; return f(); }",
        ] {
            let bails = bails(src);
            assert!(!bails.is_empty(), "should escape: {src}");
            assert!(
                bails.iter().all(|b| *b == ScalarBail::Escapes),
                "should escape, got {bails:?}: {src}"
            );
            assert!(literals_left(src) >= 1, "literal should survive: {src}");
        }
    }

    #[test]
    fn a_spread_of_the_binding_escapes_it() {
        // Two verdicts: the source literal escapes into the spread, and the
        // spreading literal is itself not plain data.
        let src = "function subject(): number { const o = { x: 1 }; const p = { ...o }; return p.x; }";
        let mut bails = bails(src);
        bails.sort();
        assert_eq!(bails, [ScalarBail::NotPlainData, ScalarBail::Escapes]);
    }

    #[test]
    fn a_dynamic_or_unknown_name_access_escapes() {
        // `o[k]` and `o.z` have no slot to resolve to, so the whole literal is
        // refused rather than half-replaced.
        for src in [
            "function subject(): number { const o: any = { x: 1 }; const k = \"x\"; return o[k]; }",
            "function subject(): number { const o: any = { x: 1 }; o.z = 2; return o.z; }",
        ] {
            assert!(!bails(src).is_empty(), "should bail: {src}");
        }
    }

    #[test]
    fn an_object_returned_by_an_inlined_callee_is_replaced_by_locals() {
        let src = "function mk(x: number) { return { x: x, y: x * 2 }; }\n\
                   function subject(n: number): number { const p = mk(n); return p.x + p.y; }";
        assert_eq!(calls_left(src), 0, "the callee must have been inlined");
        assert_eq!(literals_left(src), 0);
    }

    #[test]
    fn an_object_returned_by_a_callee_and_then_observed_stays_an_object() {
        for src in [
            "function mk(x: number) { return { x: x }; }\n\
             function subject(n: number): number { const p = mk(n); const q = p; return q.x; }",
            "function mk(x: number) { return { x: x }; }\n\
             function subject(n: number): string { const p = mk(n); return JSON.stringify(p); }",
            "function mk(x: number) { return { x: x }; }\n\
             function subject(n: number): boolean { return mk(n) === mk(n); }",
        ] {
            // The call is expanded only for a binding the proof accepts, so an
            // observed result keeps its call and allocates in the callee.
            assert!(calls_left(src) >= 1, "the call must survive: {src}");
            assert_eq!(literals_left(src), 0, "nothing is inlined into the caller: {src}");
        }
    }

    #[test]
    fn only_machine_typed_properties_are_peeled() {
        assert!(peelable(Ty::F64));
        assert!(peelable(Ty::String));
        assert!(peelable(Ty::Boolean));
        // A nested object keeps its box: peeling would need it back at every
        // read and buys nothing.
        assert!(!peelable(Ty::DynamicObject));
        assert!(!peelable(Ty::Any));
    }
}
