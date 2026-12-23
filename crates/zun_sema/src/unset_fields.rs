//! Fields that are declared with a type and may be read before they are set.
//!
//! `class Node { next: Node; }` gives `next` the type `Node`, but a new object
//! has `undefined` in it until something is stored. A slot of a number, string
//! or class instance has no such value, so a field like this one keeps the
//! dynamic slot unless the constructor of its class always sets it.
//!
//! "Always" is a path property, not a presence one. The first version of this
//! analysis asked whether a store appears anywhere in the constructor body,
//! which answered yes for
//! `constructor(a) { if (a === 3) return; this.a = a; }`: the slot stayed typed
//! and `new C(3).a` read its zero where node answers `undefined`. [`Flow`] is
//! the replacement -- it tracks, per statement list, whether a path can leave
//! with the field unset, by falling off the end, by `return`, by `break` or by
//! `continue`.
//!
//! A `throw` is not such a path: a constructor that throws hands no object
//! back, so `if (n < 0) throw new RangeError(...)` ahead of the store keeps the
//! typed slot. The hole in that is a `this` that escaped before the throw,
//! recorded in `docs/refactor-findings.md`.
//!
//! The walk is deliberately one-sided: it exists to find paths that leave the
//! field unset, and it does **not** credit every store it could prove. A store
//! inside a `try`, a `switch` whose every arm stores, and a store through
//! `const self = this` are all guaranteed in fact and all stay widened here.
//! Crediting them is a measured speed win that is blocked by a separate defect
//! -- the silent `ToNumber` on a store into a typed numeric slot -- because
//! today the widened slot is the only reason those shapes answer node's value
//! for an `any` store. `docs/refactor-findings.md` records the two probes and
//! the order the two changes have to land in.

use super::Checker;
use zun_syntax::ast::{self, Expr, Stmt};

/// Whether a new object may be seen with nothing in `field`, the declaration of
/// the class at `class_index`.
pub(crate) fn may_be_unset(
    checker: &Checker<'_>,
    program: &ast::Program,
    class_index: usize,
    field: &ast::ClassField,
) -> bool {
    let is_void = matches!(
        field.initializer.as_deref(),
        Some(Expr::Unary { op: ast::UnaryOp::Void, span, .. }) if *span == field.name.span
    );
    let info = &checker.classes[class_index];
    // Without the prelude this is a fragment for the engine itself, whose
    // classes are the typed layouts they spell.
    let of_program = checker.prelude_start != u32::MAX && info.span_start < checker.prelude_start;
    if !is_void || field.is_static || !of_program {
        return false;
    }
    let name = checker.text(&field.name);
    // One slot serves every declaration of the name along a chain, and it has
    // one representation: the first declaration decides it.
    let declares = |class: usize| {
        program.classes[class]
            .fields
            .iter()
            .any(|other| !other.is_static && checker.text(&other.name) == name)
    };
    let bases: Vec<Option<u32>> = checker.classes.iter().map(|info| info.base).collect();
    let descends = |from: usize, to: usize| {
        let mut at = bases[from];
        let mut hops = 0;
        while let Some(base) = at.filter(|_| hops <= bases.len()) {
            if base as usize == to {
                return true;
            }
            at = bases[base as usize];
            hops += 1;
        }
        false
    };
    let shared = !field.is_private
        && (0..program.classes.len()).any(|other| {
            other != class_index
                && (descends(class_index, other) || descends(other, class_index))
                && declares(other)
        });
    if shared {
        return false;
    }
    let constructor = program.classes[class_index]
        .methods
        .iter()
        .find(|method| !method.is_static && checker.text(&method.name) == "constructor");
    !constructor.is_some_and(|it| always_sets(checker, &it.body, name))
        || (!field.is_private && read_before_defined(checker, program, class_index, name))
}

/// §15.7.14: a derived class's fields are defined when `super()` returns, so a
/// base constructor that calls a method can run an override reading one of them
/// first. Only the text is searched: a base constructor saying `this.m(` where
/// a method `m` of the declaring class says `this.name`.
fn read_before_defined(
    checker: &Checker<'_>,
    program: &ast::Program,
    class_index: usize,
    name: &str,
) -> bool {
    let text = |span: zun_common::Span| {
        checker
            .source
            .get(span.start as usize..span.end as usize)
            .unwrap_or("")
    };
    let read = format!("this.{name}");
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let readers: Vec<String> = program.classes[class_index]
        .methods
        .iter()
        .filter(|method| !method.is_static && checker.text(&method.name) != "constructor")
        .filter(|method| {
            let body = text(method.span);
            body.match_indices(&read)
                .any(|(at, _)| !body[at + read.len()..].starts_with(is_word))
        })
        .map(|method| format!("this.{}(", checker.text(&method.name)))
        .collect();
    if readers.is_empty() {
        return false;
    }
    let mut walk = checker.classes[class_index].base;
    // Bounded: a cyclic `extends` chain is diagnosed elsewhere.
    for _ in 0..program.classes.len() {
        let Some(base) = walk.map(|base| base as usize) else {
            break;
        };
        let calls = program.classes[base]
            .methods
            .iter()
            .filter(|method| !method.is_static && checker.text(&method.name) == "constructor")
            .any(|method| {
                let body = text(method.span);
                readers.iter().any(|call| body.contains(call))
            });
        if calls {
            return true;
        }
        walk = checker.classes[base].base;
    }
    false
}

/// Whether the program deletes a property of the name of `field`, which is
/// declared by one of its own classes.
pub(crate) fn may_be_deleted(checker: &Checker<'_>, class_index: usize, field: &ast::ClassField) -> bool {
    checker.prelude_start != u32::MAX
        && checker.classes[class_index].span_start < checker.prelude_start
        && !field.is_static
        && !field.is_private
        && checker.deleted_names.contains(checker.text(&field.name))
}

/// Whether every way out of the constructor stores `this.name` first.
fn always_sets(checker: &Checker<'_>, body: &ast::Block, name: &str) -> bool {
    Scan { checker, name }.block(&body.statements).guaranteed()
}

/// One constructor's body, seen from one field.
struct Scan<'a, 'b> {
    checker: &'a Checker<'b>,
    /// The field being decided.
    name: &'a str,
}

/// How a statement list leaves the field, as far as the analysis can see. Each
/// flag is "there is a path out of here that has not stored the field", so the
/// safe default is `true` and a guaranteed store clears them all.
#[derive(Clone, Copy)]
struct Flow {
    /// Control reaches the end of the list with the field unset.
    falls: bool,
    /// A `return` leaves the whole constructor with the field unset. This is
    /// the one the first version of this analysis missed: it answered from
    /// "does a store appear anywhere in the body", so
    /// `constructor(a) { if (a === 3) return; this.a = a; }` kept a typed slot
    /// and `new C(3).a` read its zero where node answers `undefined` (#27).
    returns: bool,
    /// An unlabeled `break` leaves the enclosing switch or loop unset.
    breaks: bool,
    /// An unlabeled `continue` leaves the enclosing loop iteration unset.
    continues: bool,
}

impl Flow {
    /// Nothing has stored and control runs off the end: the neutral answer.
    const OPEN: Flow = Flow { falls: true, returns: false, breaks: false, continues: false };
    /// No path out of here can observe the field unset -- either it stored,
    /// or it abandoned the object (a `throw`).
    const SET: Flow = Flow { falls: false, returns: false, breaks: false, continues: false };

    fn guaranteed(self) -> bool {
        !self.falls && !self.returns && !self.breaks && !self.continues
    }

    /// The paths of both arms of a branch, taken together.
    fn or(self, other: Flow) -> Flow {
        Flow {
            falls: self.falls || other.falls,
            returns: self.returns || other.returns,
            breaks: self.breaks || other.breaks,
            continues: self.continues || other.continues,
        }
    }

    /// Everything but the falling-through path, which the caller replaces.
    fn exits(self) -> Flow {
        Flow { falls: false, ..self }
    }
}

impl Scan<'_, '_> {
    /// Run the statements in order. The first one that cannot fall through
    /// unset ends the walk: nothing after it can be reached with the field
    /// unset, whichever way that statement left.
    fn block(&self, statements: &[Stmt]) -> Flow {
        let mut out = Flow::OPEN;
        for statement in statements {
            let step = self.statement(statement);
            // The early exits of every statement so far accumulate; whether
            // control still runs off the end unset is the last one's answer.
            out = Flow { falls: step.falls, ..out.exits().or(step.exits()) };
            if !step.falls {
                return out;
            }
        }
        out
    }

    /// One statement on its own, with the field unset on entry.
    fn statement(&self, statement: &Stmt) -> Flow {
        match statement {
            Stmt::Expr(value) | Stmt::Let { init: value, .. } | Stmt::Destructure { init: value, .. } => {
                if self.stores(value) { Flow::SET } else { Flow::OPEN }
            }
            // `return (this.a = 1)` has stored by the time it leaves.
            Stmt::Return { value, .. } => {
                if value.as_ref().is_some_and(|it| self.stores(it)) {
                    Flow::SET
                } else {
                    Flow { falls: false, returns: true, breaks: false, continues: false }
                }
            }
            // A constructor that throws hands no object back, so the slot is
            // never read: `if (n < 0) throw new RangeError(...)` ahead of the
            // store keeps the typed slot. The exception is a `this` that
            // escaped before the throw, which this analysis does not see; see
            // docs/refactor-findings.md.
            Stmt::Throw { .. } => Flow::SET,
            Stmt::Break { label, .. } => Self::jump(label.is_some(), |it: &mut Flow| it.breaks = true),
            Stmt::Continue { label, .. } => {
                Self::jump(label.is_some(), |it: &mut Flow| it.continues = true)
            }
            Stmt::If { cond, then_block, else_block, .. } => {
                let taken = self.block(&then_block.statements);
                // The OXC front end spells a bare block that declares a lexical
                // name as `if (true) { ... }`, so the else arm of a literal
                // true condition is unreachable rather than empty.
                let otherwise = if matches!(cond, Expr::Bool { value: true, .. }) {
                    Flow::SET
                } else {
                    else_block.as_ref().map_or(Flow::OPEN, |block| self.block(&block.statements))
                };
                taken.or(otherwise)
            }
            // A loop body may run zero times, so a store inside one is never
            // guaranteed -- `for (let i = 0; i < n; i++) { this.a = i }` with
            // `n === 0` stores nothing. Its `break` and `continue` stay inside
            // the loop; a `return` does not.
            Stmt::While { body, .. }
            | Stmt::DoWhile { body, .. }
            | Stmt::For { body, .. }
            | Stmt::ForOf { body, .. }
            | Stmt::ForIn { body, .. } => Flow {
                falls: true,
                returns: self.block(&body.statements).returns,
                breaks: false,
                continues: false,
            },
            // A store inside a `switch` is **not** credited, even when every
            // arm including `default` stores. Crediting it is a measured speed
            // win that is held back by the silent `ToNumber` on a store into a
            // typed numeric slot: today the widened slot is what makes
            // `switch (1) { case 1: this.a = n; ... }` with `n: any` answer
            // `"x"` like node, and narrowing it answers `NaN`. See
            // docs/refactor-findings.md.
            //
            // The early exits *inside* the arms still count, which is the
            // soundness half: `switch (n) { case 1: return; } this.a = n;`
            // answers `undefined` in node, so losing that `return` would be
            // #27 again in a new shape. A `break` leaves the switch and
            // reaches the store after it, so it is absorbed here; a `return`
            // or a `continue` is not.
            Stmt::Switch { cases, .. } => {
                let mut out = Flow::OPEN;
                for case in cases {
                    out = out.or(self.block(&case.body.statements).exits());
                }
                Flow { breaks: false, ..out }
            }
            // The same two halves for `try`: no store inside the body, a
            // handler or a `finally` is credited, and every early exit inside
            // them is. `try { if (n === 3) return; } finally { } this.a = n;`
            // answers `undefined` in node.
            Stmt::Try { body, catches, finally, .. } => {
                let mut out = Flow::OPEN.or(self.block(&body.statements).exits());
                for clause in catches {
                    out = out.or(self.block(&clause.body.statements).exits());
                }
                if let Some(block) = finally {
                    out = out.or(self.block(&block.statements).exits());
                }
                out
            }
            // A labeled `break`/`continue` inside is counted as leaving the
            // constructor, so the construct under the label is read as it is.
            Stmt::Labeled { statement, .. } => self.statement(statement),
        }
    }

    /// A `break`/`continue`. A labeled one is counted as leaving the whole
    /// constructor, because resolving the target would mean tracking the label
    /// stack for no shape that occurs in a constructor.
    fn jump(labeled: bool, set: impl FnOnce(&mut Flow)) -> Flow {
        let mut out = Flow::SET;
        if labeled {
            out.returns = true;
        } else {
            set(&mut out);
        }
        out
    }

    /// Whether `value` is `this.name = ...`, or a chain of assignments with it.
    fn stores(&self, value: &Expr) -> bool {
        match value {
            Expr::FieldAssign { object, field, value, .. }
            | Expr::PrivateFieldAssign { object, field, value, .. } => {
                self.is_this(object) && self.checker.text(field) == self.name || self.stores(value)
            }
            Expr::Assign { value, .. } => self.stores(value),
            _ => false,
        }
    }

    /// Whether `object` denotes the instance under construction. A local bound
    /// to it (`const self = this`) is deliberately not followed, for the same
    /// reason the `switch` and `try` stores are not credited; see
    /// docs/refactor-findings.md.
    fn is_this(&self, object: &Expr) -> bool {
        matches!(object, Expr::Ident(it) if self.checker.text(it) == "this")
    }
}

#[cfg(test)]
mod tests {
    use crate::{check, Ty};
    use zun_syntax::oxc::parse_subset;

    /// The declared type `a` ends up with, in the first class of `body`.
    ///
    /// The prelude marker is what turns the analysis on (`of_program` in
    /// [`may_be_unset`]); an empty prelude after it is enough, and keeps these
    /// tests off the real standard library.
    fn field_ty(body: &str) -> Ty {
        let src = format!("{body}\n//# zun:prelude\n");
        let ast = parse_subset(&src, true).expect("oxc parse");
        let mut diagnostics = Vec::new();
        let hir = check(&src, &ast, &mut diagnostics);
        assert!(diagnostics.is_empty(), "sema errors: {diagnostics:?}");
        let class = hir.classes.first().expect("a class");
        let field = class.fields.iter().find(|it| it.name == "a").expect("a field named `a`");
        field.ty.clone()
    }

    /// Whether the field lost its typed slot, which is what makes it able to
    /// hold `undefined`.
    fn widened(body: &str) -> bool {
        field_ty(body) == Ty::Any
    }

    /// The constructor stores on the one path there is.
    #[test]
    fn a_plain_store_keeps_the_typed_slot() {
        assert!(!widened("class C { a: number; constructor(n: number) { this.a = n; } }"));
    }

    /// `new C(3).a` is `undefined` in node, and a typed slot answers `0`.
    #[test]
    fn an_early_return_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { if (n === 3) return; this.a = n; } }"
        ));
    }

    /// The same, with the `return` one block further in.
    #[test]
    fn a_return_nested_in_a_block_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { { if (n === 3) { return; } } this.a = n; } }"
        ));
    }

    /// A `return` out of a loop body leaves the same hole as one at the top.
    #[test]
    fn a_return_inside_a_loop_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { for (let i = 0; i < n; i++) { if (i === 2) return; } this.a = n; } }"
        ));
    }

    /// `finally` runs before the `return` completes, so the store **is**
    /// reached on every path -- and is still not credited, because a store
    /// inside a `try` is not (see `a_store_in_finally_stays_widened`). Widening
    /// here costs speed and no correctness: node answers `3`, and so does a
    /// widened slot.
    #[test]
    fn a_return_in_a_try_with_a_storing_finally_stays_widened() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { try { if (n === 3) return; } finally { this.a = n; } } }"
        ));
    }

    /// Nothing is handed back from a throwing constructor, so the guard before
    /// the store does not cost the slot.
    #[test]
    fn a_throwing_guard_keeps_the_typed_slot() {
        assert!(!widened(
            "class C { a: number; constructor(n: number) { if (n < 0) throw new Error(\"neg\"); this.a = n; } }"
        ));
    }

    /// `n === 0` runs the body zero times.
    #[test]
    fn a_store_only_inside_a_loop_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { for (let i = 0; i < n; i++) { this.a = i; } } }"
        ));
    }

    /// A `break` out of a loop still reaches a store after it.
    #[test]
    fn a_break_inside_a_loop_keeps_the_typed_slot() {
        assert!(!widened(
            "class C { a: number; constructor(n: number) { for (let i = 0; i < n; i++) { if (i === 2) break; } this.a = n; } }"
        ));
    }

    /// And so does a `continue`, which stays inside the loop as well.
    #[test]
    fn a_continue_inside_a_loop_keeps_the_typed_slot() {
        assert!(!widened(
            "class C { a: number; constructor(n: number) { for (let i = 0; i < n; i++) { if (i === 2) continue; } this.a = n; } }"
        ));
    }

    /// One arm of a branch is not every arm.
    #[test]
    fn a_store_in_one_arm_widens_the_slot() {
        assert!(widened("class C { a: number; constructor(n: number) { if (n > 0) { this.a = n; } } }"));
    }

    /// Both arms are.
    #[test]
    fn a_store_in_both_arms_keeps_the_typed_slot() {
        assert!(!widened(
            "class C { a: number; constructor(n: number) { if (n > 0) { this.a = n; } else { this.a = 0; } } }"
        ));
    }

    /// `cond && (this.a = n)` stores only when `cond` holds.
    #[test]
    fn a_short_circuited_store_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { (n > 0) && (this.a = n); } }"
        ));
    }

    /// A closure that is never called stores nothing.
    #[test]
    fn a_store_in_a_closure_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { const f = () => { this.a = n; }; } }"
        ));
    }

    /// A store in a `try` body may be cut short by a throw the `catch` swallows.
    #[test]
    fn a_store_in_a_try_body_with_a_catch_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { try { this.a = n; } catch (e) { } } }"
        ));
    }

    /// An uncaught `try` body **could** be read as an ordinary sequence -- the
    /// throw leaves the constructor and hands no object back -- and this
    /// deliberately is not. Crediting the store is a measured speed win that
    /// waits on the silent `ToNumber` of a store into a typed numeric slot: the
    /// widened slot is what makes an `any` store answer node's value, and the
    /// typed one answers `NaN`. See docs/refactor-findings.md.
    #[test]
    fn a_store_in_an_uncaught_try_body_stays_widened() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { try { this.a = n; } finally { } } }"
        ));
    }

    /// Same: a handler that stores too would close the hole, and is not
    /// credited either.
    #[test]
    fn a_store_in_the_try_body_and_every_catch_stays_widened() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { try { this.a = n; } catch (e) { this.a = 0; } } }"
        ));
    }

    /// A store in `finally` runs on every way out of the statement and is still
    /// not credited, for the same reason.
    #[test]
    fn a_store_in_finally_stays_widened() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { try { } finally { this.a = n; } } }"
        ));
    }

    /// Every arm of the switch stores, `default` included -- not credited, same
    /// reason again.
    #[test]
    fn a_switch_whose_every_arm_stores_stays_widened() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { switch (n) { case 1: this.a = 1; break; default: this.a = 9; } } }"
        ));
    }

    /// A `return` inside a `try` is a path out of the constructor and **is**
    /// counted, which is the soundness half and must survive the above:
    /// `new C(3).a` is `undefined` in node, and a typed slot would read `0`.
    #[test]
    fn a_return_inside_a_try_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { try { if (n === 3) return; } finally { } this.a = n; } }"
        ));
    }

    /// And so is a `return` inside a switch arm. node: `undefined`, `2`.
    #[test]
    fn a_return_inside_a_switch_arm_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { switch (n) { case 1: return; } this.a = n; } }"
        ));
    }

    /// A `continue` inside a switch belongs to the enclosing loop, not to the
    /// switch, so it must not escape as a path out of the constructor: node
    /// answers `3` here, which a widened slot would also answer, but widening
    /// it would be a needless loss.
    #[test]
    fn a_continue_inside_a_switch_in_a_loop_keeps_the_typed_slot() {
        assert!(!widened(
            "class C { a: number; constructor(n: number) { for (let i = 0; i < n; i++) { switch (i) { case 1: continue; } } this.a = n; } }"
        ));
    }

    /// Without `default` the discriminant may match nothing.
    #[test]
    fn a_switch_without_a_default_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { switch (n) { case 1: this.a = 1; break; } } }"
        ));
    }

    /// An arm that breaks out before storing leaves the field unset.
    #[test]
    fn a_switch_arm_that_breaks_before_storing_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { switch (n) { case 1: break; default: this.a = 9; } } }"
        ));
    }

    /// `const self = this` stores the same slot, and is deliberately not
    /// followed: the third shape held back by the `ToNumber` coercion. With the
    /// slot widened, `new C("x" as any).a` answers `"x"` as node does; followed,
    /// it would answer `NaN`. See docs/refactor-findings.md.
    #[test]
    fn a_store_through_an_alias_stays_widened() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { const self = this; self.a = n; } }"
        ));
    }

    /// Following the call would be **unsound**, not merely out of scope: `init`
    /// is an ordinary virtual method, so a subclass can override it with a body
    /// that stores nothing, and `new D(8).a` is `undefined` in node.
    #[test]
    fn a_store_in_an_init_method_still_widens_the_slot() {
        assert!(widened(
            "class C { a: number; constructor(n: number) { this.init(n); } init(n: number) { this.a = n; } }"
        ));
    }
}
